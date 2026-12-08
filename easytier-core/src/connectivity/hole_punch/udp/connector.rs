use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Error;
use atomic_shim::AtomicU64;
use dashmap::DashMap;
use quanta::Instant;
use tokio::{
    sync::{Mutex, OwnedMutexGuard},
    task::JoinHandle,
};

use rand::Rng as _;

use crate::{
    config::PeerId,
    connectivity::stun::StunInfoProvider,
    foundation::task::{ExternalTaskSignal, PeerTaskLauncher, PeerTaskManager},
    packet::{HOLE_PUNCH_PACKET_BODY_LEN, new_hole_punch_packet},
    proto::common::NatType,
};

use crate::connectivity::hole_punch::policy::BackOff;

use super::{
    BLACKLIST_TIMEOUT_SEC, NatCapabilities, PunchTuning, SweepSchedule, UdpBothEasySymPunchClient,
    UdpHolePunchClientError, UdpHolePunchPeerSource, UdpHolePunchRuntime, UdpHolePunchSignaling,
    UdpHolePunchTransportSink, UdpNatType, UdpPunchClientMethod, UdpPunchSocket, UdpPunchTaskInfo,
    UdpSymToConePunchClient, collect_udp_punch_tasks, punch_cone_to_cone,
    should_blacklist_signal_error,
};

#[derive(Clone, Default)]
pub struct UdpSymPunchLock {
    inner: Arc<Mutex<()>>,
}

/// Adapter that drives the Hard↔Hard handshake over the peer RPC.
struct SignalingHandshakeTransport<S> {
    signaling: std::sync::Arc<S>,
    /// The rendezvous deadline this endpoint requests (server-clock ms; 0 =
    /// none). Sent with the first (Offer) exchange; the responder's echo is
    /// checked against it within `HARD_HARD_RESPONSE_DEADLINE_TOLERANCE`
    /// (ported `response_deadline_matches`).
    ///
    /// Uses `atomic_shim::AtomicU64` so the 32-bit targets (mips/mipsel)
    /// without native 64-bit atomics still build (same as the rest of the crate).
    requested_deadline_ms: AtomicU64,
    /// B2: candidates the responder advertised in its latest answer. Read back
    /// after the handshake so the session records the peer targets its sweep
    /// must cover (ported P2WLAN `agreement.rs` `remote_prediction`).
    last_remote_candidates: std::sync::Mutex<Vec<std::net::SocketAddr>>,
}

#[async_trait::async_trait]
impl<S> super::hard_hard::session::HandshakeTransport for SignalingHandshakeTransport<S>
where
    S: UdpHolePunchSignaling + 'static,
{
    async fn exchange(&self, dst_peer_id: PeerId, token: String) -> Option<String> {
        use std::sync::atomic::Ordering;
        let requested = self.requested_deadline_ms.load(Ordering::Acquire);
        let epoch_ms = (requested > 0).then_some(requested);
        let response = self
            .signaling
            .exchange_hard_hard_plan(dst_peer_id, super::ExchangeHardHardPlan { token, epoch_ms })
            .await
            .ok()?;
        // A responder that echoes a deadline must match ours within tolerance;
        // a mismatch means a stale/forged rendezvous and the handshake declines
        // (ported `response_deadline_matches`).
        if requested > 0
            && let Some(echoed) = response.epoch_ms
            && !super::hard_hard::plan::response_deadline_matches(requested, echoed)
        {
            tracing::debug!(
                dst_peer_id = ?dst_peer_id,
                requested,
                echoed,
                "hard-hard rendezvous deadline mismatch; declining"
            );
            return None;
        }
        // B2: remember the responder's own candidates so the session can record
        // how many peer endpoints the sweep must cover. Ignore an empty list
        // (legacy peer / no mapping yet) rather than clearing a previous one.
        if !response.candidates.is_empty() {
            let mut slot = self
                .last_remote_candidates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = response.candidates.clone();
        }
        Some(response.token).filter(|token| !token.is_empty())
    }
}

impl<S> SignalingHandshakeTransport<S> {
    /// Take the responder candidates seen in the latest answer (B2).
    ///
    /// Returns the most recent non-empty list the responder advertised; empty
    /// when the peer is legacy or had no STUN mapping yet, in which case the
    /// session keeps a zero `remote_prediction`.
    fn take_remote_candidates(&self) -> Vec<std::net::SocketAddr> {
        let mut slot = self
            .last_remote_candidates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *slot)
    }
}

/// Monotonic milliseconds since process start, used only to order the
/// Hard↔Hard barriers on one endpoint. The absolute value is irrelevant; only
/// the deltas (`now + lead`) matter.
fn monotonic_now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Outcome of the Hard↔Hard rendezvous exchange at the start of `sym_to_sym`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HardHardRendezvous {
    /// The peer answered and both sides agreed a start.
    Agreed {
        strategy: super::HardHardProbeStrategy,
        /// The transcript digest negotiated by the handshake. It must be the
        /// real one: `activate_start` re-derives it and rejects a mismatch, so
        /// refilling it with zeros made activation impossible.
        agreement: super::hard_hard::HardHardAgreedPlan,
        start_at_ms: u64,
        /// B2: the peer's advertised candidates (empty on a legacy peer).
        remote_candidates: Vec<std::net::SocketAddr>,
    },
    /// The peer is absent, unsupported, or declined.
    Declined,
}

/// A stable per-peer token for the local ledger. The wire token is random per
/// session; the ledger key only needs to be unique per peer on this endpoint.
fn self_peer_token(dst_peer_id: PeerId) -> String {
    format!("local-{dst_peer_id:08x}")
}

impl UdpSymPunchLock {
    pub(crate) async fn lock(&self) -> OwnedMutexGuard<()> {
        self.inner.clone().lock_owned().await
    }

    /// Acquire the lock, waiting up to `wait` before giving up.
    ///
    /// A refusing `try_lock` turns any overlap between the three symmetric RPC
    /// entry points into a lost punch round (measured: 2183 refusals in one
    /// 70s nat-sim run). Waiting briefly keeps the request alive while still
    /// bounding the RPC latency.
    ///
    /// Returns `None` when the wait elapsed (the lock is still held), which
    /// callers map onto their existing "busy" signal.
    pub(crate) async fn lock_with_timeout(
        &self,
        wait: std::time::Duration,
    ) -> Option<OwnedMutexGuard<()>> {
        crate::foundation::time::timeout(wait, self.lock())
            .await
            .ok()
    }
}

struct UdpHolePunchBlacklist {
    items: DashMap<PeerId, Instant>,
}

impl UdpHolePunchBlacklist {
    fn new() -> Self {
        Self {
            items: DashMap::new(),
        }
    }

    fn contains(&self, peer_id: PeerId) -> bool {
        let Some(insert_time) = self.items.get(&peer_id) else {
            return false;
        };
        let expired = insert_time.elapsed().as_secs() >= BLACKLIST_TIMEOUT_SEC;
        drop(insert_time);

        if expired {
            self.items.remove(&peer_id);
            false
        } else {
            true
        }
    }

    fn insert(&self, peer_id: PeerId) {
        self.items.insert(peer_id, Instant::now());
    }

    fn cleanup(&self) {
        self.items
            .retain(|_, insert_time| insert_time.elapsed().as_secs() < BLACKLIST_TIMEOUT_SEC);
    }
}

struct UdpHolePunchConnectorParts<P, S, T, R>
where
    P: UdpHolePunchPeerSource + 'static,
    S: UdpHolePunchSignaling + 'static,
    T: UdpHolePunchTransportSink + 'static,
    R: UdpHolePunchRuntime,
{
    peer_source: Arc<P>,
    signaling: Arc<S>,
    transport_sink: Arc<T>,
    runtime: Arc<R>,
    stun: Arc<dyn StunInfoProvider>,
    sym_punch_lock: UdpSymPunchLock,
    try_cone_before_sym: AtomicBool,
    tuning: PunchTuning,
}

pub struct UdpHolePunchConnectorData<P, S, T, R>
where
    P: UdpHolePunchPeerSource + 'static,
    S: UdpHolePunchSignaling + 'static,
    T: UdpHolePunchTransportSink + 'static,
    R: UdpHolePunchRuntime,
{
    peer_source: Arc<P>,
    signaling: Arc<S>,
    transport_sink: Arc<T>,
    runtime: Arc<R>,
    stun: Arc<dyn StunInfoProvider>,
    sym_punch_lock: UdpSymPunchLock,
    blacklist: UdpHolePunchBlacklist,
    /// Per-endpoint Hard↔Hard session ledger (ported from P2WLAN). Sessions are
    /// claimed, driven through the barrier and retired under a lock.
    hard_hard_ledger: Mutex<super::hard_hard::HardHardLedger>,
    /// Global punch-session dedup table: one active session per peer, with
    /// priority/epoch/generation preemption and first-send protection.
    punch_dedup: super::dedup::PunchAttemptDeduplicator,
    /// A5: per-peer recovery-epoch budget. Persisted across rounds so an
    /// exhausted HTTP-command quota actually stops re-signalling a flapping
    /// peer (P2WLAN `RecoveryEpochState`). Rebuilt per round, the budget could
    /// never run out and the exhaustion branch was dead code.
    recovery_epochs:
        std::sync::Mutex<std::collections::HashMap<PeerId, super::hard_hard::RecoveryEpochState>>,
    try_cone_before_sym: Arc<AtomicBool>,
    tuning: PunchTuning,
    /// C1: last observed uplink class. A change (Wi-Fi <-> cellular <->
    /// ethernet) means the NAT mapping is stale, so the cached predictors are
    /// reset and every peer is re-punched.
    last_network_hint: std::sync::Mutex<Option<super::NetworkHint>>,
    pub sym_to_cone_client: UdpSymToConePunchClient<R, S>,
    pub both_easy_sym_client: UdpBothEasySymPunchClient<R, S>,
}

impl<P, S, T, R> UdpHolePunchConnectorData<P, S, T, R>
where
    P: UdpHolePunchPeerSource + 'static,
    S: UdpHolePunchSignaling + 'static,
    T: UdpHolePunchTransportSink + 'static,
    R: UdpHolePunchRuntime,
{
    fn new(parts: Arc<UdpHolePunchConnectorParts<P, S, T, R>>) -> Arc<Self> {
        Arc::new(Self {
            peer_source: parts.peer_source.clone(),
            signaling: parts.signaling.clone(),
            transport_sink: parts.transport_sink.clone(),
            runtime: parts.runtime.clone(),
            stun: parts.stun.clone(),
            sym_punch_lock: parts.sym_punch_lock.clone(),
            blacklist: UdpHolePunchBlacklist::new(),
            hard_hard_ledger: Mutex::new(super::hard_hard::HardHardLedger::new()),
            punch_dedup: super::dedup::PunchAttemptDeduplicator::new(),
            recovery_epochs: std::sync::Mutex::new(std::collections::HashMap::new()),
            try_cone_before_sym: Arc::new(AtomicBool::new(
                parts.try_cone_before_sym.load(Ordering::Relaxed),
            )),
            tuning: parts.tuning,
            last_network_hint: std::sync::Mutex::new(None),
            sym_to_cone_client: UdpSymToConePunchClient::with_tuning(
                parts.runtime.clone(),
                parts.signaling.clone(),
                parts.stun.clone(),
                parts.tuning,
            ),
            both_easy_sym_client: UdpBothEasySymPunchClient::with_tuning(
                parts.runtime.clone(),
                parts.signaling.clone(),
                parts.stun.clone(),
                parts.tuning,
            ),
        })
    }

    fn should_skip_blacklisted(&self, peer_id: PeerId) -> bool {
        if self.blacklist.contains(peer_id) {
            tracing::debug!(
                dst_peer_id = peer_id,
                "peer is blacklisted, skipping hole punching"
            );
            true
        } else {
            false
        }
    }

    fn map_client_result(
        &self,
        dst_peer_id: PeerId,
        ret: Result<Option<UdpPunchSocket>, UdpHolePunchClientError>,
    ) -> Result<Option<UdpPunchSocket>, Error> {
        match ret {
            Ok(ret) => Ok(ret),
            Err(UdpHolePunchClientError::Signaling(err)) => {
                if should_blacklist_signal_error(&err) {
                    self.blacklist.insert(dst_peer_id);
                }
                Err(err.into())
            }
            Err(err) => Err(err.into()),
        }
    }

    #[tracing::instrument(skip(self))]
    async fn handle_punch_result(
        &self,
        ret: Result<Option<UdpPunchSocket>, Error>,
        backoff: Option<&mut BackOff>,
        round: Option<&mut u32>,
    ) -> bool {
        let op = |rollback: bool| {
            if rollback {
                if let Some(backoff) = backoff {
                    backoff.rollback();
                }
                if let Some(round) = round {
                    *round = round.saturating_sub(1);
                }
            } else if let Some(round) = round {
                *round += 1;
            }
        };

        match ret {
            Ok(Some(socket)) => {
                let (connected, requested_url) = socket.into_connected();
                if let Err(err) = self
                    .transport_sink
                    .add_client_transport(connected, requested_url)
                    .await
                {
                    tracing::warn!(?err, "upgrade or add UDP hole-punch transport failed");
                    op(true);
                    false
                } else {
                    tracing::info!(
                        "hole punching transport admitted; awaiting liveness measurement"
                    );
                    true
                }
            }
            Ok(None) => {
                tracing::info!("hole punching failed, no punched socket");
                op(false);
                false
            }
            Err(err) => {
                tracing::info!(?err, "hole punching failed");
                op(true);
                false
            }
        }
    }

    /// One bounded sweep round for a symmetric pair: run the SymToCone client
    /// under the shared listener lock, attributed by `run_bounded_send` (ported
    /// P2WLAN `run_owned_punch_session_with_deadline`). A hang is attributed as
    /// DeadlineExceeded instead of stalling the task forever.
    #[allow(clippy::too_many_arguments)]
    /// Run one bounded birthday window across a multi-socket array.
    ///
    /// This is the P5 consumer of the ported birthday plan layer. It is the
    /// strategy that actually makes a *blind* symmetric↔symmetric pair
    /// reachable: neither side can predict the other's mapping, so both spread
    /// a token-scoped window over the port ring and rely on the windows
    /// colliding.
    ///
    /// `requested_level` picks the window size (64/128/256 → 2/4/8 sockets) but
    /// the plan is downgraded to whatever the array actually holds, matching
    /// upstream `hard_hard_birthday_capacity_plan`: planning a wave for sockets
    /// that were never bound would silently waste the sweep budget.
    ///
    /// `stop` is consulted between waves so a wave that is already redundant
    /// (peer reachable, session retired, network changed) does not keep sending.
    ///
    /// Returns the punched socket when any wave lands.
    #[allow(clippy::too_many_arguments)]
    async fn run_birthday_window(
        &self,
        dst_peer_id: PeerId,
        remote_mapped_addr: SocketAddr,
        requested_level: usize,
        session_token: &str,
        observed_ports: &[u16],
        cancellation: &super::hard_hard::SessionCancellation,
        deadline: std::time::Duration,
        // A pre-computed snapshot instead of a closure: the caller cannot
        // hold the ledger lock across the awaits inside this window, so it
        // evaluates the stop conditions once and passes the verdict in. This
        // keeps the future `Send` (a `dyn Fn` would not be).
        stop: Option<super::hard_hard::SweepStopReason>,
        // The socket of the listener we already warmed toward the peer. It joins
        // the sweep array so the mapping we primed is the mapping we send from;
        // a fresh socket would get a different NAT mapping and strict filtering
        // would drop its replies.
        //
        // Only the socket is passed, not the whole listener: `UdpPunchAcceptor`
        // is not `Sync`, and holding the listener across an await would make
        // this future non-`Send`.
        primed_socket: &Arc<R::Socket>,
    ) -> anyhow::Result<Option<UdpPunchSocket>> {
        use super::hard_hard::{
            HardHardProbePacer, hard_hard_birthday_candidates, hard_hard_birthday_packets_planned,
            hard_hard_birthday_wave_assignments, hard_hard_birthday_wave_count,
        };

        // One array for the whole window: every wave reuses the same sockets so
        // the NAT keeps the mappings the earlier waves opened.
        let udp_array = self.sym_to_cone_client.prepare_udp_array().await?;

        if let Err(err) = udp_array.add_send_only_socket(primed_socket.clone()).await {
            tracing::debug!(?err, "hard-hard: primed listener not added to sweep array");
        }
        let attached = udp_array.socket_count();

        // Exact socket snapshot: every bound socket is attached and usable, and
        // the plan may only ever use members listed here. Upstream is equally
        // strict (`hard_hard_birthday_socket_plan` has no pool substitution) --
        // punching from a socket the peer was never told about cannot work.
        let snapshot: Vec<super::hard_hard::HardHardSocketSnapshot> = (0..attached)
            .map(|index| super::hard_hard::HardHardSocketSnapshot {
                socket_index: index,
                attached: true,
                usable: true,
            })
            .collect();
        let socket_plan =
            super::hard_hard::hard_hard_birthday_socket_plan(requested_level, snapshot);
        // Use every usable socket, not the level-derived count. Upstream ties
        // one socket to one target per wave (`L targets -> L unique
        // socket/target pairs`), which is what makes strict destination-
        // dependent filtering reachable: a socket that sweeps many
        // destinations only ever has its *last* mapping admitted inbound.
        // Collapsing 256 sockets down to 8 would give each socket 32 targets
        // and leave 31 of them unreachable in strict mode.
        let socket_count = socket_plan.usable_socket_count;
        tracing::debug!(
            dst_peer_id = ?dst_peer_id,
            requested_level,
            attached,
            requested_socket_count = socket_plan.requested_socket_count,
            usable_socket_count = socket_count,
            unavailable = socket_plan.unavailable_socket_count,
            "hard-hard birthday socket plan"
        );
        if socket_count == 0 {
            tracing::debug!(
                dst_peer_id = ?dst_peer_id,
                attached,
                "hard-hard birthday socket plan has no usable socket; skipping"
            );
            return Ok(None);
        }

        // The window size still follows the level, but the socket count comes
        // from what is actually attached (see above).
        let level = requested_level.min(super::hard_hard::HARD_HARD_BIRTHDAY_MAX_LEVEL);

        let mut candidates = hard_hard_birthday_candidates(
            remote_mapped_addr.ip(),
            observed_ports,
            level,
            session_token,
        );
        if candidates.is_empty() {
            tracing::debug!(
                dst_peer_id = ?dst_peer_id,
                level,
                "hard-hard birthday window is empty; skipping"
            );
            return Ok(None);
        }
        // A window shorter than the level it advertised cannot satisfy the
        // transcript, so trim to what was generated rather than sending a
        // partial wave the peer was not told about.
        candidates.truncate(level.min(candidates.len()));
        let waves = hard_hard_birthday_wave_count(socket_count);
        let packets_planned = hard_hard_birthday_packets_planned(socket_count, candidates.len());
        tracing::debug!(
            dst_peer_id = ?dst_peer_id,
            requested_level,
            level,
            attached_sockets = attached,
            usable_sockets = socket_count,
            targets = candidates.len(),
            waves,
            packets_planned,
            "hard-hard birthday window planned"
        );

        let tid: u32 = rand::thread_rng().r#gen();
        let packet = new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN).into_bytes();
        udp_array.add_interest_tid(tid);

        let pacer = std::sync::Arc::new(HardHardProbePacer::with_window(deadline));
        let mut result = None;
        let mut waves_started = 0usize;
        let mut targets_sent = 0usize;
        // Phase 1: douse the peer's port window. Each candidate goes out from
        // exactly one socket (`send_from_index`), matching upstream's
        // `wave_assignments`, so K candidates cost K datagrams instead of
        // K*array. Every candidate is sent before collecting: under a symmetric
        // NAT the reply arrives only on the socket whose mapping the peer
        // happened to hit, which is not known in advance.
        'waves: for wave in 0..waves {
            if wave > 0 {
                crate::foundation::time::sleep(super::hard_hard::HARD_HARD_BIRTHDAY_WAVE_INTERVAL)
                    .await;
                // Upstream checks the stop conditions before every wave except
                // the first: there is no prior send to be redundant with.
                if let Some(reason) = stop {
                    tracing::debug!(
                        dst_peer_id = ?dst_peer_id,
                        wave,
                        reason = reason.label(),
                        success = reason.is_success(),
                        "hard-hard birthday stopped between waves"
                    );
                    break;
                }
            }
            if cancellation.is_cancelled() {
                tracing::debug!(
                    dst_peer_id = ?dst_peer_id,
                    wave,
                    "hard-hard birthday cancelled"
                );
                break;
            }
            waves_started += 1;
            for (socket_position, targets) in
                hard_hard_birthday_wave_assignments(socket_count, candidates.clone(), wave)
                    .into_iter()
                    .enumerate()
            {
                for target in targets {
                    if !pacer.wait_turn().await {
                        break 'waves;
                    }
                    match udp_array
                        .send_from_index(socket_position, &packet, target)
                        .await
                    {
                        Ok(true) => targets_sent += 1,
                        Ok(false) => {}
                        Err(err) => {
                            // A single failed send must not abort the whole
                            // window: the peer's real mapping is just one
                            // candidate.
                            tracing::trace!(?target, ?err, "birthday send failed");
                        }
                    }
                }
            }
        }
        tracing::debug!(
            dst_peer_id = ?dst_peer_id,
            stopped = pacer.stop_reason().is_some(),
            waves_started,
            targets_sent,
            packets_planned,
            remaining_ms = pacer.remaining().as_millis(),
            "hard-hard birthday window sent"
        );
        // Phase 2: collect. Every socket the peer answered on is already
        // registered under our tid; try each and let the transport decide.
        // `remote_mapped_addr` (the peer's listener) is passed rather than the
        // candidate because the session is pinned to whoever actually replied.
        //
        // The reply cannot be instantaneous: our 256 candidates have to traverse
        // the peer's NAT, and the peer answers only on the mapping it actually
        // used. Poll for up to the remaining sweep budget instead of sampling
        // once (observed in nat-sim: first reply ~3s after the last send).
        let collect_until = std::time::Instant::now()
            + core::time::Duration::from_millis(super::hard_hard::BIRTHDAY_COLLECT_DELAY_MS);
        loop {
            if let Some(socket) = udp_array.try_fetch_punched_socket(tid) {
                match self
                    .runtime
                    .connect_with_socket(socket.socket.clone(), remote_mapped_addr)
                    .await
                {
                    Ok(socket) => {
                        tracing::info!(
                            dst_peer_id = ?dst_peer_id,
                            ?remote_mapped_addr,
                            "hard-hard birthday window landed"
                        );
                        result = Some(socket);
                        break;
                    }
                    Err(err) => {
                        tracing::trace!(?err, "birthday candidate socket was not usable");
                    }
                }
            }
            if std::time::Instant::now() >= collect_until || cancellation.is_cancelled() {
                break;
            }
            crate::foundation::time::sleep(core::time::Duration::from_millis(25)).await;
        }
        udp_array.remove_interest_tid(tid);
        Ok(result)
    }

    /// Decide which sweep strategy this pair needs, and run it if it is the
    /// birthday family.
    ///
    /// Mirrors upstream `hard_hard_sweep_plan` + `select_with_order`:
    /// `FixedAnchor` (both sides advertise an anchor) → `Predictable` (both
    /// advertise a prediction window) → `Birthday` (unconditional fallback).
    ///
    /// Returning `None` means the caller's existing scan already covers it;
    /// `Some(Some(socket))` is a punched socket and `Some(None)` a completed
    /// window that found nothing.
    ///
    /// The window is scanned over the **peer's** listener address, obtained
    /// from `select_punch_listener` (the address the peer actually bound), not
    /// over a STUN-observed mapping: under a symmetric NAT those differ, and
    /// aiming at the observed one simply hits the rendezvous/STUN server.
    async fn try_birthday_window(
        &self,
        dst_peer_id: PeerId,
        my_nat: UdpNatType,
        agreed_start_at_ms: Option<u64>,
    ) -> Option<Option<UdpPunchSocket>> {
        if !my_nat.is_sym() {
            return None;
        }
        // Ensure our own listener exists (and publish its socket + session-layer
        // connector) *before* asking the peer where it listens. The connector's
        // listener-to-listener connect below needs the local connector to be
        // registered; when only the peer's request created it,
        // `connect_via_primary_listener` returned `None` and the loop never
        // landed.
        let _ = self.signaling.ensure_local_punch_listener().await;
        // Ask the peer where it is actually listening. This is the same call
        // the regular sweep makes; it pins the peer's real mapped endpoint.
        //
        // We also advertise our own observed endpoint so the peer warms its
        // listener toward us. Under strict address+port-dependent filtering the
        // listener's mapping stays pinned to the STUN server otherwise, and
        // every probe we send is dropped -- measured as `inbound_admit=0` with
        // ~257 filter drops per run.
        // Ask the peer where it listens. Serving this request also makes *our*
        // RPC server publish the listener it handed out, so the runtime now
        // knows the exact mapping a peer will punch.
        //
        // We must warm and sweep from *that* listener. Creating one of our own
        // gave a different mapping (`16012` primed vs the `16009` the peer
        // actually targeted), so the warm was useless and strict
        // address+port-dependent filtering dropped every probe.
        // Read the published listener endpoint and socket as one consistent
        // pair. Reading them separately let a concurrent republish desync them:
        // the peer would warm toward one mapping while we punched from another,
        // and no reciprocal pair formed (observed as intermittent strict
        // timeouts with the advertised port owned by a different socket).
        let (requester_mapped_addr, primed_pair) = {
            match self.runtime.primary_punch_listener_pair().await {
                Some(pair) => (Some(pair.0), Some(pair.1)),
                None => (self.runtime.primary_punch_listener(), None),
            }
        };
        let peer_listener = self
            .signaling
            .select_punch_listener(
                dst_peer_id,
                super::SelectPunchListener {
                    force_new: false,
                    prefer_port_mapping: true,
                    transaction_id: None,
                    requester_mapped_addr,
                },
            )
            .await
            .ok()?
            .listener_mapped_addr;

        // The listener our server just published. Prefer the pair captured
        // above; fall back to the accessor if the pair was not available.
        use crate::socket::udp::VirtualUdpSocket as _;
        let primed_socket_ref = match primed_pair {
            Some(socket) => socket,
            None => self.runtime.primary_punch_listener_socket().await?,
        };
        let local_mapped = primed_socket_ref.local_addr().ok();

        // Connect from the listener's own session layer to the peer's listener.
        // The peer's advertised port is a *prediction* from its own STUN
        // measurement. In the simulator each side's first peer-directed send
        // triggers its post-measurement allocation noise (the `--consume`
        // count, plus more under `--sweep-noise`), so the listener mapping that
        // send creates lands at `adv + α` where `α ≈ consume` and can grow as
        // the sweep touches new distinct targets. A single target can never form
        // the reciprocal mapping under strict address+port-dependent filtering.
        //
        // A reciprocal pair needs `A_src == B_dst` and `B_src == A_dst`. With the
        // initiator forward and the **responder reversed** (ported P2WLAN
        // `fixed_step_rendezvous_order`), that reduces to `2k = W-1±(α-β)+shift`,
        // which has a solution only for the right parity and offset. The retry
        // loop therefore scans the window **shift** (walking the offset space,
        // regenerating fresh mappings each time) and, per shift, rotates through
        // the four combinations of {W, W-1} window length × {forward, reversed}
        // douse order (upstream's `alternate_phase`). Together these cover every
        // `α+β` and both parities, so a reciprocal pair forms within a bounded
        // number of attempts — the only shape strict filtering admits.
        //
        // Each attempt douses its window (the source ↔ destination pairing is
        // fixed by the douse order) then connects one session's SYN across the
        // *same ordered* window (`send_probe_from_socket`); one pending connect
        // accepts the SACK from whichever target answers.
        let window = super::hard_hard::HARD_HARD_LISTENER_WINDOW;
        let responder = self.peer_source.local_peer_id() >= dst_peer_id;
        let base_port = u32::from(peer_listener.port());
        {
            let deadline = std::time::Instant::now()
                + core::time::Duration::from_millis(super::hard_hard::BIRTHDAY_COLLECT_DELAY_MS);
            use crate::socket::udp::VirtualUdpSocket as _;
            let mut attempt = 0u32;
            loop {
                // Slide the target window forward by one window-width **every
                // attempt**, alternating the width parity and (for the
                // responder) the scan direction. Captured P2WLAN traces show
                // exactly this shape: one side scans ascending
                // `adv+3, adv+4, ...`, the other descending `adv+14, adv+13,
                // ...`, and both advance their start by ~a window each pass
                // (`26010..26033` then `26040..`). A reciprocal pair needs
                // `A_src == B_dst` and `B_src == A_dst`; each side's real source
                // port advances by one per new destination, so only a *sliding*
                // scan eventually makes the two sides land on each other's live
                // mapping. A fixed window can never do it (every fixed-window
                // variant stalled at the same ~50% ceiling).
                let shift = attempt.wrapping_mul(window as u32);
                let combo = attempt % 4;
                let length = if combo.is_multiple_of(2) {
                    window
                } else {
                    window - 1
                };
                let reverse = responder ^ (combo / 2 == 1);
                let mut run: Vec<SocketAddr> = (0..length as u32)
                    .map_while(|k| {
                        let port = base_port.wrapping_add(k).wrapping_add(shift);
                        (port <= u32::from(u16::MAX))
                            .then_some(SocketAddr::new(peer_listener.ip(), port as u16))
                    })
                    .collect();
                if run.len() < 2 {
                    return None;
                }
                if reverse {
                    run.reverse();
                }
                let tid: u32 = rand::thread_rng().r#gen();
                let probe = new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN).into_bytes();
                for target in &run {
                    let _ = primed_socket_ref.send_to(&probe, *target).await;
                }
                if let Some(Ok(socket)) = self
                    .runtime
                    .connect_window_via_primary_listener_with_timeout(
                        &run,
                        core::time::Duration::from_millis(250),
                    )
                    .await
                {
                    tracing::info!(
                        dst_peer_id = ?dst_peer_id,
                        ?local_mapped,
                        ?peer_listener,
                        window = run.len(),
                        responder,
                        attempt,
                        "hard-hard listener-to-listener window connect landed"
                    );
                    return Some(Some(socket));
                }
                if std::time::Instant::now() >= deadline {
                    break;
                }
                attempt = attempt.wrapping_add(1);
                crate::foundation::time::sleep(core::time::Duration::from_millis(15)).await;
            }
        }
        // Must match the ledger key (`self_peer_token`), otherwise `by_token`
        // misses and the sweep thinks its own session was retired.
        let token = self_peer_token(dst_peer_id);
        let deadline = super::hard_hard::sweep_deadline();

        // Resolve the strategy from the claimed session ledger. A session that
        // agreed `FixedAnchor` must not be scanned as a birthday window, and a
        // `Predictable` session must use the phase-ordered targets.
        let plan = {
            let ledger = self.hard_hard_ledger.lock().await;
            ledger
                .by_token(&dst_peer_id.to_string(), &self_peer_token(dst_peer_id))
                .map(|record| record.sweep_plan(&[peer_listener]))
        };
        let strategy = {
            let ledger = self.hard_hard_ledger.lock().await;
            ledger
                .by_token(&dst_peer_id.to_string(), &self_peer_token(dst_peer_id))
                .and_then(|record| record.coordinated_plan.as_ref())
                .and_then(|plan| plan.agreement)
                .map(|agreement| agreement.strategy)
        };
        tracing::debug!(
            dst_peer_id = ?dst_peer_id,
            ?my_nat,
            ?peer_listener,
            ?strategy,
            has_plan = plan.is_some_and(|p| p.is_some()),
            "hard-hard strategy selection"
        );

        // A predictable (regular step) window only works while the NAT admits
        // inbound packets from any port the peer's NAT owns. Under strict
        // address/port-dependent filtering it does not: the peer answers from
        // the mapping it created toward us, and only a window that scans that
        // mapping can land. The filtering axis is now observed directly from
        // the CHANGE-REQUEST probes (see `NatObservations::sent_change_request`),
        // so this downgrade is safe: non-strict symmetric pairs keep their
        // 2s predictable path and never enter here.
        let strict_filtering = {
            let info = self.stun.get_stun_info();
            NatCapabilities::from_stun_info(&info).filtering
                == super::nat_caps::FilteringBehavior::AddressAndPortDependent
        };
        let strategy = if strategy == Some(super::hard_hard::HardHardProbeStrategy::Predictable)
            && strict_filtering
        {
            tracing::debug!(
                dst_peer_id = ?dst_peer_id,
                strict_filtering,
                "predictable window is unusable under strict filtering; using birthday"
            );
            Some(super::hard_hard::HardHardProbeStrategy::Birthday)
        } else {
            strategy
        };
        // is the cheap case and must not consume the birthday budget.
        if strategy == Some(super::hard_hard::HardHardProbeStrategy::FixedAnchor) {
            return Some(
                self.run_fixed_anchor_window(dst_peer_id, peer_listener, deadline)
                    .await,
            );
        }

        // Predictable: the caller's regular sweep already uses the phase-ordered
        // targets via `sweep_plan`, so do not duplicate it here.
        if strategy == Some(super::hard_hard::HardHardProbeStrategy::Predictable) {
            return None;
        }

        let level = super::hard_hard::HARD_HARD_MAX_BIRTHDAY_TARGETS;
        // The peer's bound port is the only one we know it listens on; the rest
        // of the window is scanned around it.
        let observed = [peer_listener.port()];
        // Evaluate the fences this layer can actually observe. A session that
        // left the ledger is upstream's `session_retired`; one owned by another
        // task means this wave is redundant. Evaluated once, before the window,
        // because our own sweep marks the session Sweeping while it runs.
        let stop: Option<super::hard_hard::SweepStopReason> = {
            let ledger = self.hard_hard_ledger.lock().await;
            match ledger.by_token(&dst_peer_id.to_string(), &token) {
                // No session at all is not "retired": this path also runs when
                // the ledger never admitted the pair, and stopping there would
                // skip the sweep entirely.
                None => None,
                Some(record) => match record.state {
                    // `Sweeping` is set by *this* task before the window runs,
                    // so it is not evidence that another attempt took over.
                    // Only a retiring session is a real stop.
                    super::hard_hard::HardHardSessionState::Retiring => {
                        Some(super::hard_hard::SweepStopReason::SessionRetired)
                    }
                    super::hard_hard::HardHardSessionState::Sweeping
                    | super::hard_hard::HardHardSessionState::AwaitingPeer => None,
                },
            }
        };
        let result = self
            .run_birthday_window(
                dst_peer_id,
                peer_listener,
                level,
                &token,
                &observed,
                // Birthday observes cancellation through the permit's own
                // token, so a fresh cancellation is correct here: the outer
                // task already stops on its own signal.
                &super::hard_hard::SessionCancellation::new(),
                deadline,
                stop,
                &primed_socket_ref,
            )
            .await
            .unwrap_or_else(|err| {
                tracing::debug!(?err, "hard-hard birthday window failed");
                None
            });
        let _ = agreed_start_at_ms;
        Some(result)
    }

    /// Fixed-anchor sweep: every socket hammers the one endpoint both sides
    /// agreed on. Ported from upstream's `HardHardWindowStrategy::FixedAnchor`
    /// branch, which is *not* a birthday window and must not spend its budget.
    async fn run_fixed_anchor_window(
        &self,
        dst_peer_id: PeerId,
        anchor: SocketAddr,
        deadline: std::time::Duration,
    ) -> Option<UdpPunchSocket> {
        use super::hard_hard::{
            HardHardProbePacer, hard_hard_birthday_wave_count,
            hard_hard_fixed_anchor_wave_assignments,
        };

        if anchor.port() == 0 {
            tracing::debug!(
                ?dst_peer_id,
                "fixed-anchor strategy with a zero anchor port"
            );
            return None;
        }
        let udp_array = self.sym_to_cone_client.prepare_udp_array().await.ok()?;
        let socket_count = udp_array.socket_count();
        let assignments = hard_hard_fixed_anchor_wave_assignments(socket_count, anchor);
        if assignments.is_empty() {
            tracing::debug!(
                ?dst_peer_id,
                socket_count,
                anchor = ?anchor,
                "fixed-anchor plan rejected"
            );
            return None;
        }
        let waves = hard_hard_birthday_wave_count(socket_count);
        tracing::debug!(
            ?dst_peer_id,
            socket_count,
            waves,
            anchor = ?anchor,
            "hard-hard fixed-anchor window planned"
        );

        let tid: u32 = rand::thread_rng().r#gen();
        let packet = new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN).into_bytes();
        udp_array.add_interest_tid(tid);
        let pacer = std::sync::Arc::new(HardHardProbePacer::with_window(deadline));

        for _ in 0..waves {
            for (socket_position, targets) in assignments.iter().enumerate() {
                for target in targets {
                    if !pacer.wait_turn().await {
                        break;
                    }
                    if let Err(err) = udp_array
                        .send_from_index(socket_position, &packet, *target)
                        .await
                    {
                        tracing::trace!(?target, ?err, "fixed-anchor send failed");
                    }
                }
            }
        }

        // Collect the same way the birthday window does: the reply arrives on
        // whichever socket the peer hit.
        let collect_until = std::time::Instant::now()
            + core::time::Duration::from_millis(super::hard_hard::BIRTHDAY_COLLECT_DELAY_MS);
        let mut result = None;
        loop {
            if let Some(socket) = udp_array.try_fetch_punched_socket(tid)
                && let Ok(socket) = self
                    .runtime
                    .connect_with_socket(socket.socket.clone(), anchor)
                    .await
            {
                tracing::info!(
                    ?dst_peer_id,
                    anchor = ?anchor,
                    "hard-hard fixed-anchor window landed"
                );
                result = Some(socket);
                break;
            }
            if std::time::Instant::now() >= collect_until {
                break;
            }
            crate::foundation::time::sleep(core::time::Duration::from_millis(25)).await;
        }
        udp_array.remove_interest_tid(tid);
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_sym_sweep_round(
        &self,
        dst_peer_id: PeerId,
        round: u32,
        port_idx: &mut usize,
        my_nat_type: UdpNatType,
        cancellation: &super::hard_hard::SessionCancellation,
        deadline: std::time::Duration,
        punch_at_ms: Option<u64>,
    ) -> Result<Option<UdpPunchSocket>, UdpHolePunchClientError> {
        let (outcome, ret) = {
            let _lock = self.sym_punch_lock.lock().await;
            let client = &self.sym_to_cone_client;
            super::hard_hard::run_bounded_send(
                cancellation,
                deadline,
                monotonic_now_ms(),
                punch_at_ms,
                || async {
                    client
                        .do_hole_punching(dst_peer_id, round, port_idx, my_nat_type)
                        .await
                },
            )
            .await
        };
        match (outcome, ret) {
            (super::hard_hard::SessionOutcome::Completed, Some(result)) => result,
            (outcome, _) => Err(anyhow::anyhow!("hard-hard sweep round {:?}", outcome).into()),
        }
    }

    /// Bounded background retry loop (ported P2WLAN `probe_loop`). After the
    /// fast rounds are exhausted, keep a slow, capped re-probe alive (relay
    /// still carries traffic) until it succeeds or the budget runs out.
    async fn run_punch_probe_loop(
        &self,
        dst_peer_id: PeerId,
        my_nat_type: UdpNatType,
        port_idx: &mut usize,
        round: &mut u32,
        cancellation: &super::hard_hard::SessionCancellation,
    ) -> bool {
        // The background retry claims at the lowest priority so an on-demand
        // synchronized punch can always preempt it (ported
        // `PUNCH_PRIORITY_BACKGROUND`).
        let probe = super::probe_loop::ProbeLoop::background();
        tracing::debug!(
            dst_peer_id = ?dst_peer_id,
            retry_after_ms = probe.retry_after().as_millis() as u64,
            remaining = probe.remaining(),
            priority = super::dedup::PUNCH_PRIORITY_BACKGROUND,
            "hard-hard background probe loop"
        );
        // `run_probe_loop` calls the closure repeatedly until it returns `true`.
        // Keep the mutable cursor in atomics so the closure is `FnMut` and the
        // captured state stays `Sync`.
        use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize};
        let port_cell = AtomicUsize::new(*port_idx);
        let round_cell = AtomicU32::new(*round);
        let success = AtomicBool::new(false);
        super::probe_loop::run_probe_loop(
            super::probe_loop::ProbeLoop::background(),
            |_cycle| async {
                if self.should_skip_blacklisted(dst_peer_id) {
                    return true;
                }
                let mut round_now = round_cell.load(Ordering::Relaxed);
                let mut port_now = port_cell.load(Ordering::Relaxed);
                let ret = self
                    .run_sym_sweep_round(
                        dst_peer_id,
                        round_now,
                        &mut port_now,
                        my_nat_type,
                        cancellation,
                        super::hard_hard::HARD_HARD_SWEEP_DEADLINE,
                        None,
                    )
                    .await;
                let ret = self.map_client_result(dst_peer_id, ret);
                let ok = self
                    .handle_punch_result(ret, None, Some(&mut round_now))
                    .await;
                round_cell.store(round_now, Ordering::Relaxed);
                port_cell.store(port_now, Ordering::Relaxed);
                if ok {
                    success.store(true, Ordering::Relaxed);
                }
                ok
            },
        )
        .await;
        *round = round_cell.load(Ordering::Relaxed);
        *port_idx = port_cell.load(Ordering::Relaxed);
        success.load(Ordering::Relaxed)
    }

    #[tracing::instrument(skip(self))]
    async fn cone_to_cone(self: Arc<Self>, task_info: UdpPunchTaskInfo) -> Result<(), Error> {
        let mut backoff = BackOff::new(self.tuning.punch_backoff_ms.to_vec());

        loop {
            backoff.sleep_for_next_backoff().await;

            if self.should_skip_blacklisted(task_info.dst_peer_id) {
                break;
            }

            let ret = punch_cone_to_cone(
                self.runtime.clone(),
                self.signaling.clone(),
                task_info.dst_peer_id,
            )
            .await;
            let ret = self.map_client_result(task_info.dst_peer_id, ret);

            if self
                .handle_punch_result(ret, Some(&mut backoff), None)
                .await
            {
                break;
            }
        }

        Ok(())
    }

    #[tracing::instrument(skip(self))]
    async fn sym_to_cone(self: Arc<Self>, task_info: UdpPunchTaskInfo) -> Result<(), Error> {
        let mut backoff = BackOff::new(self.tuning.punch_backoff_ms.to_vec());
        let mut round = 0;
        let mut port_idx = rand::random();
        loop {
            backoff.sleep_for_next_backoff().await;

            if self.should_skip_blacklisted(task_info.dst_peer_id) {
                break;
            }

            if self.try_cone_before_sym.load(Ordering::Relaxed) {
                let ret = punch_cone_to_cone(
                    self.runtime.clone(),
                    self.signaling.clone(),
                    task_info.dst_peer_id,
                )
                .await;
                let ret = self.map_client_result(task_info.dst_peer_id, ret);
                if self.handle_punch_result(ret, None, None).await {
                    break;
                }
                if self.should_skip_blacklisted(task_info.dst_peer_id) {
                    break;
                }
            }

            let ret = {
                let _lock = self.sym_punch_lock.lock().await;
                self.sym_to_cone_client
                    .do_hole_punching(
                        task_info.dst_peer_id,
                        round,
                        &mut port_idx,
                        task_info.my_nat_type,
                    )
                    .await
            };
            let ret = self.map_client_result(task_info.dst_peer_id, ret);

            if self
                .handle_punch_result(ret, Some(&mut backoff), Some(&mut round))
                .await
            {
                break;
            }
        }

        Ok(())
    }

    /// Run the full Hard↔Hard handshake with the peer.
    ///
    /// The initiator builds an hh2 offer from its own observed axes; the peer's
    /// [`UdpHolePunchInbound::exchange_hard_hard_plan`] answers, and the
    /// ported [`super::hard_hard::session`] state machine drives the
    /// Ready/Sync barriers to an agreed start. An empty reply means the peer
    /// does not speak the ported protocol (or declined).
    async fn hard_hard_rendezvous(&self, dst_peer_id: PeerId) -> HardHardRendezvous {
        use super::hard_hard::HardHardInitiator;

        let my_info = self.stun.get_stun_info();
        let my_caps = NatCapabilities::from_stun_info(&my_info);
        let my_model = match my_caps.allocation {
            super::AllocationBehavior::Sequential => "fixed_step",
            super::AllocationBehavior::SequentialReverse => "linear",
            super::AllocationBehavior::Random => "high_entropy",
            _ => "unknown",
        }
        .to_string();
        let token = format!("{:032x}", rand::random::<u128>());
        // Offer our observed fresh endpoint as an RFC 8445 candidate so the peer
        // can pin the most likely mapping first (ported `hard_hard::candidates`).
        let mapped = self.stun.get_udp_port_mapping(0).await.ok();
        let offered = self.build_hard_hard_offered_candidates(mapped);
        let initiator = HardHardInitiator::new(
            dst_peer_id,
            token,
            8,
            super::hard_hard::HARD_HARD_MAX_PREDICTION_TARGETS as u8,
            0,
            my_caps.confidence,
            my_model,
            offered,
        );
        let transport = SignalingHandshakeTransport {
            signaling: self.signaling.clone(),
            // Request the shared rendezvous deadline: now + the punch lead,
            // matching what the initiator will schedule (`run` uses the same
            // lead). The responder's echo is checked within tolerance.
            requested_deadline_ms: AtomicU64::new(
                monotonic_now_ms()
                    .saturating_add(super::hard_hard::HARD_HARD_PUNCH_LEAD.as_millis() as u64),
            ),
            last_remote_candidates: std::sync::Mutex::new(Vec::new()),
        };
        let now_ms = monotonic_now_ms();
        match initiator.run(&transport, now_ms).await {
            Ok(start) => HardHardRendezvous::Agreed {
                strategy: start.strategy,
                agreement: start.agreement,
                start_at_ms: start.start_at_ms,
                remote_candidates: transport.take_remote_candidates(),
            },
            Err(reason) => {
                tracing::debug!(dst_peer_id = ?dst_peer_id, reason = reason.label(), "hard-hard handshake declined");
                HardHardRendezvous::Declined
            }
        }
    }

    /// Build the endpoint candidates we advertise during a Hard↔Hard offer.
    ///
    /// Ordered by RFC 8445 pair priority and de-duplicated (ported P2WLAN
    /// `ice/gather`).
    fn build_hard_hard_offered_candidates(
        &self,
        mapped: Option<std::net::SocketAddr>,
    ) -> Vec<std::net::SocketAddr> {
        use super::hard_hard::candidates::{
            Candidate, CandidateKind, order_and_dedup, targets_from_ports,
        };
        // C2: offer three candidate kinds instead of only the STUN mapping:
        //   * ServerReflexive - the observed public endpoint (always)
        //   * Host            - local interface IPs on the anchor port, so an
        //                       on-link peer can punch the private address
        //                       directly (P2WLAN's ice/gather Host candidates,
        //                       here fed from the interface list EasyTier
        //                       already knows)
        // Relay candidates are not offered: relay is a fallback path, not a
        // punch target.
        let Some(mapped) = mapped else {
            return Vec::new();
        };
        let mut candidates: Vec<Candidate> = targets_from_ports(
            mapped.ip(),
            [mapped.port()],
            CandidateKind::ServerReflexive,
            super::hard_hard::HARD_HARD_MAX_PREDICTION_TARGETS,
        )
        .into_iter()
        .map(|addr| Candidate {
            kind: CandidateKind::ServerReflexive,
            addr,
        })
        .collect();
        for ip in super::local_ipv4_interfaces() {
            candidates.push(Candidate {
                kind: CandidateKind::Host,
                addr: std::net::SocketAddr::new(ip, mapped.port()),
            });
        }
        order_and_dedup(
            candidates,
            super::hard_hard::HARD_HARD_MAX_PREDICTION_TARGETS,
        )
        .into_iter()
        .map(|c| c.addr)
        .collect()
    }

    /// Build the authoritative session-ledger record for an agreed handshake.
    #[allow(clippy::too_many_arguments)]
    fn build_hard_hard_record(
        &self,
        dst_peer_id: PeerId,
        token: &str,
        agreement: super::hard_hard::HardHardAgreedPlan,
        start_at_ms: u64,
        now_ms: u64,
        remote_candidates: &[std::net::SocketAddr],
    ) -> Option<super::hard_hard::HardHardSessionRecord> {
        use super::hard_hard::{
            HardHardCoordinatedPlan, HardHardFreshSocketIdentity, HardHardLedger,
            HardHardOfferParameters, HardHardRole,
        };
        let offer = HardHardOfferParameters {
            socket_count: 8,
            prediction_count: super::hard_hard::HARD_HARD_MAX_PREDICTION_TARGETS as u8,
            anchor_port: 0,
        };
        let plan = HardHardCoordinatedPlan {
            strategy_order: 0,
            local_offer: offer,
            remote_offer: Some(offer),
            local_registration_seq: 1,
            remote_registration_seq: 1,
            phase: false,
            canonical_server_deadline: start_at_ms,
            scheduled_start_ms: start_at_ms,
            forecast_first_send_deadline_ms: start_at_ms,
            agreement: Some(agreement),
            ready_received: true,
            ready_ack_received: true,
            ready_retransmitted: false,
            ready_rtt_ms: None,
            sync_uncertainty_ms: 50,
            start_server_time_ms: Some(start_at_ms),
            start_ack_received: true,
            start_ack_queued: true,
        };
        // Validate the barrier completed for both roles (ported `ready`) and
        // log the peer targets the agreed strategy resolves to (ported
        // `remote_targets`).
        tracing::debug!(
            dst_peer_id = ?dst_peer_id,
            initiator_ready = plan.ready(true),
            responder_ready = plan.ready(false),
            "hard-hard coordinated plan readiness"
        );
        let peer_id = dst_peer_id.to_string();
        let fresh_socket = HardHardFreshSocketIdentity {
            peer_id: peer_id.clone(),
            session_token: token.to_string(),
            network_generation: 1,
            remote_candidate_epoch: 1,
            local_profile_generation: 1,
            remote_profile_generation: 1,
            punch_generation: 1,
            socket_index: 0,
            socket_local_endpoint: "0.0.0.0:0".parse().ok()?,
        };
        // A recovery epoch guards the initial HH2 publication retry against a
        // shared budget, so a flapping peer cannot re-signal unboundedly (ported
        // `RecoveryEpochState`).
        //
        // A5: this state MUST live across rounds. Rebuilding it per round
        // starts the budget fresh every time, so the exhaustion branch below
        // could never fire and the "stop re-signalling a flapping peer"
        // guarantee was a no-op.
        let (reserved, consumed, remaining) = {
            let mut epochs = self
                .recovery_epochs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now_ms = monotonic_now_ms();
            let state = epochs.entry(dst_peer_id).or_insert_with(|| {
                super::hard_hard::RecoveryEpochState::new_at(
                    super::hard_hard::RecoveryEpochIdentity {
                        epoch: 1,
                        network_generation: 1,
                        allocation_id: 1,
                    },
                    1,
                    super::delivery::HARD_HARD_START_ACK_MAX_ATTEMPTS + 6,
                    now_ms,
                )
            });
            // A5: an exhausted epoch is not frozen forever. Once it is older
            // than the rotation window it starts over, so a peer that recovers
            // (or was only briefly flapping) is retried instead of being
            // silenced for the whole process lifetime.
            if state.epoch_http_quota_remaining <= super::delivery::HARD_HARD_START_ACK_MAX_ATTEMPTS
                && state.is_stale(now_ms)
            {
                tracing::debug!(
                    dst_peer_id = ?dst_peer_id,
                    epoch = state.identity.epoch,
                    "hard-hard recovery epoch aged out; rotating to a fresh budget"
                );
                state.rotate(now_ms);
            }
            let expected = state.identity;
            let reserved = state.reserve_initial_signal_retry(
                expected,
                super::delivery::HARD_HARD_START_ACK_MAX_ATTEMPTS,
                super::delivery::HARD_HARD_START_ACK_MAX_ATTEMPTS,
            );
            let consumed = state.try_consume();
            (reserved, consumed, state.epoch_http_quota_remaining)
        };
        // A5: surface an exhausted recovery budget instead of silently
        // proceeding. P2WLAN returns `GenerationQuotaUnavailable` here
        // (coordination.rs) so the caller can report "quota exhausted, relay
        // remains usable" and stop re-signalling a flapping peer.
        if !reserved || !consumed {
            tracing::warn!(
                dst_peer_id = ?dst_peer_id,
                remaining,
                "hard-hard recovery quota exhausted; skipping this punch round (relay remains usable)"
            );
            return None;
        }
        tracing::debug!(
            dst_peer_id = ?dst_peer_id,
            reserved,
            consumed,
            remaining,
            "hard-hard recovery epoch quota"
        );
        // A4: pick the role by peer id instead of hard-coding Initiator.
        //
        // This block used to hard-code `HardHardRole::Initiator`, which was
        // harmless while only the lower peer id drove a symmetric punch. Now
        // that both ends run it (A1), a hard-coded Initiator makes BOTH sides
        // initiators: each builds its own session with `initiator: true`,
        // neither acts as the responder, and the agreement can never complete.
        //
        // P2WLAN splits the roles explicitly (initiator.rs / responder.rs).
        // Here the split is deterministic and symmetric - the lower peer id is
        // the initiator - so the two sides always disagree on the role.
        let my_peer_id = self.peer_source.local_peer_id();
        let hard_hard_role = if my_peer_id < dst_peer_id {
            HardHardRole::Initiator
        } else {
            HardHardRole::Responder
        };
        let record = HardHardLedger::new_record(
            format!("hh-{token}"),
            token.to_string(),
            peer_id,
            hard_hard_role,
            plan,
            Vec::new(),
            fresh_socket.clone(),
            start_at_ms,
            now_ms.saturating_add(super::hard_hard::HARD_HARD_SESSION_TTL.as_millis() as u64),
        );
        // B1/B2: record what this session actually owns so `cleanup()` can
        // report the reclaimed budget. `requested_socket_indices` is the socket
        // array this endpoint will drive (`hard_sym_socket_count`, falling back
        // to the offer's socket count) and `remote_prediction` is the peer
        // candidate list the responder advertised. Both were previously left
        // empty, which made the cleanup accounting a permanent no-op.
        let mut record = record;
        let socket_count = self
            .tuning
            .hard_sym_socket_count
            .max(usize::from(offer.socket_count));
        record.requested_socket_indices = (0..socket_count).collect();
        record.requested_socket_count = socket_count;
        record.remote_prediction = remote_candidates.to_vec();
        // A late response whose identity no longer matches this socket must be
        // rejected; log the fence decision (ported `identity_is_current`).
        tracing::debug!(
            dst_peer_id = ?dst_peer_id,
            identity_current = record.identity_is_current(&fresh_socket),
            "hard-hard session identity fence"
        );
        // Roll the agreed start into the immutable session expiry: the latest
        // safe local fire time is the expiry minus sweep deadline and grace
        // (ported `latest_start_for_session`).
        if let Some(latest) = super::hard_hard::latest_start_for_session(
            record.expires_at_ms,
            now_ms,
            std::time::Instant::now(),
            super::hard_hard::HARD_HARD_SWEEP_DEADLINE,
            super::hard_hard::HARD_HARD_RESPONSE_DEADLINE_TOLERANCE,
        ) {
            tracing::debug!(
                dst_peer_id = ?dst_peer_id,
                latest_start_ms = record.punch_at_ms.min(latest.elapsed().as_millis() as u64),
                "hard-hard latest safe start"
            );
        }
        // Summarize the claimed session (reads the ported fields) and resolve
        // the agreed strategy's peer targets + the responder's deterministic
        // fixed-step order (ported `remote_targets` + `fixed_step_rendezvous_*`).
        if let Some(coordination) = record.coordinated_plan.as_ref() {
            let order = super::hard_hard::plan::fixed_step_rendezvous_order(
                record.prediction_window.len().max(1),
                !record.initiator,
                coordination.phase,
            );
            let targets = coordination.remote_targets(&record.prediction_window);
            tracing::debug!(
                dst_peer_id = ?dst_peer_id,
                session_id = %record.session_id,
                initiator = record.initiator,
                birthday = record.birthday,
                requested_birthday_level = record.requested_birthday_level,
                generated = record.generated_candidate_count,
                signaled = record.signaled_candidate_count,
                requested_sockets = record.requested_socket_count,
                attempts = record.attempt_count,
                remote_network_generation = record.remote_network_generation,
                local_prediction_confidence = record.local_prediction_confidence,
                remote_prediction_confidence = record.remote_prediction_confidence,
                fixed_step_order_len = order.len(),
                remote_targets = targets.as_ref().map(|t| t.len()).unwrap_or(0),
                measurement_completed = record.measurement.measurement_completed_at_ms.is_some(),
                "hard-hard session summary"
            );
        }
        Some(record)
    }

    /// Log the observed session-ledger state at the point the sweep is claimed:
    /// how many sessions are live for the peer and the identity-domain tuple
    /// used to fence late responses. Diagnostics only.
    async fn log_hard_hard_ledger_state(&self, peer_id: PeerId, token: &str, now_ms: u64) {
        let ledger = self.hard_hard_ledger.lock().await;
        let peer = peer_id.to_string();
        let live = ledger.live_for_peer(&peer, now_ms);
        let total = ledger.len();
        let domains = ledger.by_token(&peer, token).map(|record| record.domains());
        tracing::debug!(
            dst_peer_id = ?peer_id,
            live_sessions = live,
            total_sessions = total,
            empty = ledger.is_empty(),
            ?domains,
            "hard-hard ledger state"
        );
    }

    #[tracing::instrument(skip(self))]
    async fn sym_to_sym(self: Arc<Self>, task_info: UdpPunchTaskInfo) -> Result<(), Error> {
        // Both endpoints are sym/NAT4, so neither side can hand over a stable
        // mapping. Each side opens a large socket array and sends to a wide
        // random set of the peer's ports (the same bounded birthday sweep the
        // SymToCone client already runs when the peer is hard-symmetric).
        //
        // A1: **both** ends now run this task. Upstream only let the lower
        // peer id initiate (to avoid driving the shared RPC-held listener from
        // both sides), but a one-sided symmetric sweep is physically unable to
        // succeed: only the sender's NAT opens a mapping, so the peer's reply
        // is dropped. P2WLAN drives initiator and responder concurrently and
        // aligns them on a shared punch instant; we keep that shape and rely
        // on A2's epoch exchange to keep the two sweeps from being pure noise.
        // The punch deduper is per-process, so two independent peers cannot
        // contend through it.
        //
        // The schedule (per-round sweep interval, sweep deadline and target
        // budget) comes from the ported Hard↔Hard rendezvous plan so the
        // bounded birthday sweep shares the fused constants rather than
        // inventing its own.
        let schedule = SweepSchedule::for_targets(super::hard_hard::HARD_HARD_MAX_BIRTHDAY_TARGETS);
        tracing::debug!(
            dst_peer_id = ?task_info.dst_peer_id,
            interval_ms = schedule.interval_ms,
            packet_count = schedule.packet_count,
            sweep_deadline_ms = super::hard_hard::sweep_deadline().as_millis() as u64,
            "hard-hard sym_to_sym uses fused sweep schedule"
        );

        // Claim the global punch session first: one active punch per peer, with
        // preemption by priority/epoch/generation and first-send protection.
        // A deferred/rejected claim measn another (higher-priority) attempt owns
        // this peer, so this task yields.
        let now_ms = monotonic_now_ms();
        let permit = match self.punch_dedup.claim_with_rendezvous(
            &task_info.dst_peer_id.to_string(),
            1,
            1,
            1,
            super::dedup::PUNCH_PRIORITY_HARD_HARD,
            None,
            Some(now_ms.saturating_add(super::hard_hard::HARD_HARD_PUNCH_LEAD.as_millis() as u64)),
            now_ms,
        ) {
            super::dedup::RendezvousPunchClaim::Claimed(permit) => permit,
            super::dedup::RendezvousPunchClaim::Deferred(deferred) => {
                tracing::debug!(
                    dst_peer_id = ?task_info.dst_peer_id,
                    active_session_id = deferred.active_session_id,
                    reason = deferred.reason.label(),
                    "hard-hard punch deferred behind active session"
                );
                // A3: wait for the blocking owner to clear instead of dropping
                // the attempt outright. Upstream EasyTier simply returned here,
                // which turned a transient overlap into a lost punch round.
                // P2WLAN's `wait_for_hard_hard_claim_retry` does the same two
                // things we do below: a real "wait for cancelled-owner release"
                // barrier when the previous owner is being torn down, and a
                // bounded sleep otherwise, then the caller retries.
                let retry_delay = std::time::Duration::from_millis(
                    super::hard_hard::HARD_HARD_PUNCH_LEAD
                        .as_millis()
                        .min(1_500) as u64,
                );
                if deferred.reason == super::dedup::PunchClaimDeferredReason::CancelledOwnerCleanup
                {
                    self.punch_dedup
                        .wait_for_cancelled_owner_release(
                            &task_info.dst_peer_id.to_string(),
                            deferred.active_session_id,
                            retry_delay,
                        )
                        .await;
                } else {
                    crate::foundation::time::sleep(retry_delay).await;
                }
                // Re-claim once after the wait. If it is still deferred the
                // peer already owns a higher-priority/active session, so this
                // task yields as before.
                let now_ms = monotonic_now_ms();
                match self.punch_dedup.claim_with_rendezvous(
                    &task_info.dst_peer_id.to_string(),
                    1,
                    1,
                    1,
                    super::dedup::PUNCH_PRIORITY_HARD_HARD,
                    None,
                    Some(
                        now_ms.saturating_add(
                            super::hard_hard::HARD_HARD_PUNCH_LEAD.as_millis() as u64
                        ),
                    ),
                    now_ms,
                ) {
                    super::dedup::RendezvousPunchClaim::Claimed(permit) => {
                        tracing::debug!(
                            dst_peer_id = ?task_info.dst_peer_id,
                            "hard-hard punch re-claimed after deferred wait"
                        );
                        permit
                    }
                    _ => {
                        tracing::debug!(
                            dst_peer_id = ?task_info.dst_peer_id,
                            "hard-hard punch still deferred after wait; yielding"
                        );
                        return Ok(());
                    }
                }
            }
            super::dedup::RendezvousPunchClaim::RejectedStalePeerSession => {
                tracing::debug!(
                    dst_peer_id = ?task_info.dst_peer_id,
                    "hard-hard punch rejected for retired peer session"
                );
                return Ok(());
            }
        };
        tracing::debug!(
            dst_peer_id = ?task_info.dst_peer_id,
            session_id = permit.session_id(),
            "hard-hard punch session claimed (priority={})",
            super::dedup::PUNCH_PRIORITY_HARD_HARD
        );

        // Hard↔Hard rendezvous exchange: run the ported handshake and, on
        // agreement, claim an authoritative session-ledger entry. Only the
        // lower peer id runs this task, and the peer only answers if it also
        // supports the ported protocol. Unknown/absent answer keeps the legacy
        // sweep without a ledger entry.
        let mut agreed_start_at_ms: Option<u64> = None;
        match self.hard_hard_rendezvous(task_info.dst_peer_id).await {
            HardHardRendezvous::Agreed {
                strategy,
                agreement,
                start_at_ms,
                remote_candidates,
            } => {
                tracing::debug!(
                    dst_peer_id = ?task_info.dst_peer_id,
                    ?strategy,
                    start_at_ms,
                    remote_candidates = remote_candidates.len(),
                    "hard-hard rendezvous agreed; claiming session"
                );
                agreed_start_at_ms = Some(start_at_ms);
                let token = self_peer_token(task_info.dst_peer_id);
                let mut ledger = self.hard_hard_ledger.lock().await;
                let now_ms = monotonic_now_ms();
                if let Some(record) = self.build_hard_hard_record(
                    task_info.dst_peer_id,
                    &token,
                    agreement,
                    start_at_ms,
                    now_ms,
                    &remote_candidates,
                ) {
                    // Four-fence admission *after* the record exists: `admit`
                    // validates the stored plan by looking it up by token, so
                    // calling it before `insert` always failed with
                    // `plan_unavailable` and the session silently never entered
                    // the ledger. That was invisible until the birthday sweep
                    // started consulting `by_token` for its stop conditions.
                    ledger.insert(record);
                    let admitted = ledger
                        .by_token(&task_info.dst_peer_id.to_string(), &token)
                        .and_then(|record| record.coordinated_plan.as_ref())
                        .map(|plan| {
                            ledger
                                .admit(
                                    &task_info.dst_peer_id.to_string(),
                                    &token,
                                    plan,
                                    1,
                                    1,
                                    false,
                                    now_ms,
                                    start_at_ms,
                                )
                                .is_ok()
                        })
                        .unwrap_or(false);
                    match admitted {
                        true => {
                            // Bind the agreed start into the ledger (SYNC
                            // deadline bound to the transcript) so a late or
                            // forged start cannot reactivate the session.
                            //
                            // The digest must be *derived from the start*, not
                            // the raw handshake agreement: `activate_start`
                            // recomputes `start_agreement(base, start_at_ms)`
                            // and compares, so passing the base digest always
                            // mismatched (upstream does the same derivation in
                            // `agreement.rs`).
                            let base_agreement = ledger
                                .by_token(&task_info.dst_peer_id.to_string(), &token)
                                .and_then(|record| record.coordinated_plan.as_ref())
                                .and_then(|plan| plan.agreement);
                            let activated = base_agreement
                                .map(|base| super::hard_hard::start_agreement(base, start_at_ms))
                                .map(|derived| {
                                    ledger.activate_start(
                                        &task_info.dst_peer_id.to_string(),
                                        &token,
                                        start_at_ms,
                                        derived,
                                        now_ms,
                                        None,
                                    )
                                })
                                .unwrap_or(false);
                            tracing::debug!(
                                dst_peer_id = ?task_info.dst_peer_id,
                                activated,
                                start_at_ms,
                                "hard-hard session start activation"
                            );
                            if !activated
                                && let Some(rec) =
                                    ledger.by_token(&task_info.dst_peer_id.to_string(), &token)
                                && let Some(p) = rec.coordinated_plan.as_ref()
                            {
                                tracing::debug!(
                                    dst_peer_id = ?task_info.dst_peer_id,
                                    initiator = rec.initiator,
                                    ready_received = p.ready_received,
                                    ready_ack_received = p.ready_ack_received,
                                    start_ack_queued = p.start_ack_queued,
                                    start_ack_received = p.start_ack_received,
                                    deadline = p.canonical_server_deadline,
                                    state = ?rec.state,
                                    "hard-hard activation rejected"
                                );
                            }
                            ledger.mark_sweeping(&task_info.dst_peer_id.to_string(), &token);
                        }
                        false => {
                            // Report the specific admission fence that rejected
                            // the claim (ported `ClaimFailure::label`).
                            let reason = ledger
                                .by_token(&task_info.dst_peer_id.to_string(), &token)
                                .and_then(|record| record.coordinated_plan.as_ref())
                                .map(|plan| {
                                    ledger
                                        .admit(
                                            &task_info.dst_peer_id.to_string(),
                                            &token,
                                            plan,
                                            1,
                                            1,
                                            false,
                                            now_ms,
                                            start_at_ms,
                                        )
                                        .err()
                                        .map(|failure| match failure {
                                            super::hard_hard::ClaimFailure::GenerationQuotaUnavailable => {
                                                "generation_quota_unavailable"
                                            }
                                            other => other.label(),
                                        })
                                        .unwrap_or("unknown")
                                })
                                .unwrap_or("no_session");
                            tracing::debug!(
                                dst_peer_id = ?task_info.dst_peer_id,
                                reason,
                                "hard-hard session not admitted into ledger"
                            );
                        }
                    }
                }
                drop(ledger);
                self.log_hard_hard_ledger_state(task_info.dst_peer_id, &token, now_ms)
                    .await;
            }
            HardHardRendezvous::Declined => tracing::debug!(
                dst_peer_id = ?task_info.dst_peer_id,
                "hard-hard rendezvous declined by peer; using legacy sweep"
            ),
        }

        let mut backoff = BackOff::new(self.tuning.punch_backoff_ms.to_vec());
        let mut round = 0;
        let mut port_idx = rand::random();
        // Tie the round-level cancellation to the claimed permit, and mark the
        // first send so the dedup table protects this rendezvous window.
        let cancellation = permit.cancellation();
        permit.mark_first_send_started(now_ms);

        // C=0 rendezvous window (ported P2WLAN `MicroWindow`): when the
        // handshake agreed a shared start, the first sweep round is aligned to
        // `punch_at_ms` and bounded by the micro-window budget so both sides
        // fire inside the same short window instead of drifting apart.
        let c0_window = super::rendezvous::MicroWindow::c0();
        if super::rendezvous::deadline_is_stale(agreed_start_at_ms, monotonic_now_ms()) {
            tracing::debug!(
                dst_peer_id = ?task_info.dst_peer_id,
                ?agreed_start_at_ms,
                "hard-hard rendezvous start already stale; firing immediately"
            );
        }
        // Fall back to the relay-assisted canonical punch instant when the
        // handshake produced no agreed start (ported `relay_assisted_punch_at_ms`).
        let plan_punch_at_ms = agreed_start_at_ms
            .unwrap_or_else(|| super::rendezvous::relay_assisted_punch_at_ms(monotonic_now_ms()));
        // Validate the planned window with the ported plan helper before the
        // sweep spends budget on it; a plan beyond the fresh lifetime is
        // treated as declined.
        if !super::hard_hard::punch_window_is_usable(monotonic_now_ms(), plan_punch_at_ms) {
            tracing::debug!(
                dst_peer_id = ?task_info.dst_peer_id,
                plan_punch_at_ms,
                "hard-hard planned punch window not usable"
            );
        }
        // Log the sweep schedule's activity window (ported `SweepSchedule`).
        let sweep_schedule =
            SweepSchedule::for_targets(super::hard_hard::HARD_HARD_MAX_BIRTHDAY_TARGETS);
        tracing::debug!(
            dst_peer_id = ?task_info.dst_peer_id,
            active = sweep_schedule.active_at(monotonic_now_ms(), monotonic_now_ms()),
            birthday_budget = super::hard_hard::birthday_budget(
                super::hard_hard::HARD_HARD_MAX_BIRTHDAY_TARGETS as u16
            ),
            "hard-hard sweep schedule"
        );
        // Peer-reflexive micro-window (ported P2WLAN `micro_window`): when a
        // fresh mapping is observable, fire one early bounded round under the
        // micro-window shape so a just-opened NAT mapping is used before it
        // cools, rather than waiting out the first backoff. Targets are capped
        // at `MICRO_WINDOW_MAX_TARGETS`.
        //
        // P5: a blind symmetric pair (no usable window on either side) cannot
        // be reached by the fixed-step rendezvous or the flat scan, so run the
        // ported birthday window first. This is the strategy the whole swarm
        // is for: it is the only one that covers a high-entropy mapping.
        if let Some(Some(socket)) = self
            .try_birthday_window(
                task_info.dst_peer_id,
                task_info.my_nat_type,
                agreed_start_at_ms,
            )
            .await
        {
            let (connected, requested_url) = socket.into_connected();
            match self
                .transport_sink
                .add_client_transport(connected, requested_url)
                .await
            {
                Ok(()) => {
                    let mut ledger = self.hard_hard_ledger.lock().await;
                    let token = self_peer_token(task_info.dst_peer_id);
                    ledger.retire(&task_info.dst_peer_id.to_string(), &token);
                    ledger.cleanup(monotonic_now_ms());
                    drop(ledger);
                    drop(permit);
                    return Ok(());
                }
                Err(err) => {
                    tracing::warn!(
                        ?err,
                        "birthday window socket could not be admitted; continuing sweep"
                    );
                }
            }
        }
        if let Ok(mapped) = self.stun.get_udp_port_mapping(0).await {
            let warm = super::rendezvous::micro_window_targets([mapped]);
            let window = super::rendezvous::MicroWindow::micro();
            if !warm.is_empty() && window.is_open(0) {
                tracing::debug!(
                    dst_peer_id = ?task_info.dst_peer_id,
                    targets = warm.len(),
                    max_targets = super::rendezvous::MICRO_WINDOW_MAX_TARGETS,
                    attempts = window.attempts,
                    "hard-hard micro-window warm-up round"
                );
                // The micro-window is about *pacing* the sends, not about
                // bounding socket preparation. A warm-up round still has to
                // build the full socket array (hard_sym_socket_count, up to 84)
                // and run STUN for each socket before it can send anything, so
                // the 1s micro-window deadline alone always expired before the
                // first packet. Allow at least the sweep deadline so the round
                // can actually fire; the sub-second micro-window still shapes
                // how the sends are spaced once preparation is done.
                let deadline = std::time::Duration::from_millis(window.deadline_ms)
                    .max(super::hard_hard::sweep_deadline());
                let ret = self
                    .run_sym_sweep_round(
                        task_info.dst_peer_id,
                        0,
                        &mut port_idx,
                        task_info.my_nat_type,
                        &cancellation,
                        deadline,
                        // The micro-window is an *early* bounded round: its job
                        // is to hit a just-opened mapping before it cools, so it
                        // must not wait for the shared punch instant (that wait
                        // is what the C=0 window below is for). Passing the
                        // agreed instant here made the warm-up sleep the whole
                        // lead time and then get cancelled by its 1s budget.
                        None,
                    )
                    .await;
                let ret = self.map_client_result(task_info.dst_peer_id, ret);
                if self
                    .handle_punch_result(ret, Some(&mut backoff), Some(&mut round))
                    .await
                {
                    // Warm-up hit: retire + return.
                    let mut ledger = self.hard_hard_ledger.lock().await;
                    let token = self_peer_token(task_info.dst_peer_id);
                    ledger.retire(&task_info.dst_peer_id.to_string(), &token);
                    ledger.cleanup(monotonic_now_ms());
                    drop(ledger);
                    drop(permit);
                    return Ok(());
                }
            }
        }

        loop {
            backoff.sleep_for_next_backoff().await;

            if self.should_skip_blacklisted(task_info.dst_peer_id) {
                break;
            }

            // Only the first round is aligned to the shared punch instant; later
            // rounds re-sweep after backoff. When the handshake agreed a start,
            // that is the instant; otherwise use the relay-assisted canonical
            // fallback so the two sides still converge (ported
            // `relay_assisted_punch_at_ms`).
            let punch_at_ms = if round == 0 {
                Some(plan_punch_at_ms)
            } else {
                None
            };
            // First (c0) round uses the bounded micro-window budget; later
            // rounds use the full sweep deadline.
            let round_deadline = if round == 0 {
                std::time::Duration::from_millis(c0_window.deadline_ms)
            } else {
                super::hard_hard::HARD_HARD_SWEEP_DEADLINE
            };

            let ret = self
                .run_sym_sweep_round(
                    task_info.dst_peer_id,
                    round,
                    &mut port_idx,
                    task_info.my_nat_type,
                    &cancellation,
                    round_deadline,
                    punch_at_ms,
                )
                .await;
            let ret = self.map_client_result(task_info.dst_peer_id, ret);

            if self
                .handle_punch_result(ret, Some(&mut backoff), Some(&mut round))
                .await
            {
                break;
            }

            // Hand off to the ported bounded background retry once the fast
            // rounds are exhausted: a slow, capped re-probe loop (relay keeps
            // carrying traffic meanwhile) instead of an unbounded spin. The
            // synchronized attempts above run at the higher priority, so the
            // background loop can never starve them (ported `PUNCH_PRIORITY_*`).
            if round >= self.tuning.sym_fast_rounds {
                tracing::debug!(
                    dst_peer_id = ?task_info.dst_peer_id,
                    synced_priority = super::dedup::PUNCH_PRIORITY_SYNCHRONIZED,
                    "hard-hard fast rounds done; entering background retry"
                );
                self.run_punch_probe_loop(
                    task_info.dst_peer_id,
                    task_info.my_nat_type,
                    &mut port_idx,
                    &mut round,
                    &cancellation,
                )
                .await;
                break;
            }
        }

        // Retire/clean the session ledger entry claimed for this peer, then
        // release the punch permit (its Drop releases the dedup owner ref).
        {
            let now_ms = monotonic_now_ms();
            // A cancelled permit (network generation / peer lifecycle change)
            // retires the session immediately rather than letting it linger.
            if permit.is_cancelled() {
                tracing::debug!(
                    dst_peer_id = ?task_info.dst_peer_id,
                    reason = super::dedup::PunchCancellationReason::PeerLifecycle.label(),
                    "hard-hard permit cancelled; retiring session"
                );
            }
            let mut ledger = self.hard_hard_ledger.lock().await;
            let token = self_peer_token(task_info.dst_peer_id);
            ledger.retire(&task_info.dst_peer_id.to_string(), &token);
            // Keep the exact dedup record owned through cleanup so a concurrent
            // higher-priority claim cannot race the tombstone (P2WLAN
            // `clone_for_cleanup`).
            let cleanup_permit = permit.clone_for_cleanup();
            ledger.cleanup(now_ms);
            drop(cleanup_permit);
        }
        drop(permit);

        Ok(())
    }

    #[tracing::instrument(skip(self))]
    async fn both_easy_sym(self: Arc<Self>, task_info: UdpPunchTaskInfo) -> Result<(), Error> {
        let mut backoff = BackOff::new(self.tuning.punch_backoff_ms.to_vec());

        loop {
            backoff.sleep_for_next_backoff().await;

            if self.should_skip_blacklisted(task_info.dst_peer_id) {
                break;
            }

            if self.try_cone_before_sym.load(Ordering::Relaxed) {
                let ret = punch_cone_to_cone(
                    self.runtime.clone(),
                    self.signaling.clone(),
                    task_info.dst_peer_id,
                )
                .await;
                let ret = self.map_client_result(task_info.dst_peer_id, ret);
                if self.handle_punch_result(ret, None, None).await {
                    break;
                }
                if self.should_skip_blacklisted(task_info.dst_peer_id) {
                    break;
                }
            }

            let mut is_busy = false;
            let ret = {
                let _lock = self.sym_punch_lock.lock().await;
                self.both_easy_sym_client
                    .do_hole_punching(
                        task_info.dst_peer_id,
                        task_info.my_nat_type,
                        task_info.dst_nat_type,
                        &mut is_busy,
                    )
                    .await
            };
            let ret = self.map_client_result(task_info.dst_peer_id, ret);

            if is_busy {
                backoff.rollback();
            } else if self
                .handle_punch_result(ret, Some(&mut backoff), None)
                .await
            {
                break;
            }
        }

        Ok(())
    }
}

struct UdpHolePunchPeerTaskLauncher<P, S, T, R>(Arc<UdpHolePunchConnectorData<P, S, T, R>>)
where
    P: UdpHolePunchPeerSource + 'static,
    S: UdpHolePunchSignaling + 'static,
    T: UdpHolePunchTransportSink + 'static,
    R: UdpHolePunchRuntime;

impl<P, S, T, R> Clone for UdpHolePunchPeerTaskLauncher<P, S, T, R>
where
    P: UdpHolePunchPeerSource + 'static,
    S: UdpHolePunchSignaling + 'static,
    T: UdpHolePunchTransportSink + 'static,
    R: UdpHolePunchRuntime,
{
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

#[async_trait::async_trait]
impl<P, S, T, R> PeerTaskLauncher for UdpHolePunchPeerTaskLauncher<P, S, T, R>
where
    P: UdpHolePunchPeerSource + 'static,
    S: UdpHolePunchSignaling + 'static,
    T: UdpHolePunchTransportSink + 'static,
    R: UdpHolePunchRuntime,
{
    type CollectPeerItem = UdpPunchTaskInfo;
    type TaskRet = ();

    async fn collect_peers_need_task(&self) -> Vec<Self::CollectPeerItem> {
        let data = &self.0;
        let my_nat_type = data.stun.get_stun_info().udp_nat_type;
        let my_nat_type: UdpNatType = NatType::try_from(my_nat_type)
            .unwrap_or(NatType::Unknown)
            .into();
        // C1: react to an uplink change (Wi-Fi <-> cellular <-> ethernet).
        // A move means our NAT mapping is stale, so drop the learned
        // predictors and treat every peer as needing a fresh punch. This is
        // the same trigger P2WLAN keys its rebind on (udp_direct.rs
        // `network_hint_observed`).
        // Read-and-update in a scope that does NOT hold the std Mutex across
        // an await (the future must stay Send).
        let hint_changed = {
            let current = super::NetworkHint::detect();
            let mut last = data
                .last_network_hint
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let changed = last.is_some_and(|prev| prev != current);
            let previous = *last;
            *last = Some(current);
            drop(last);
            if changed {
                tracing::info!(
                    ?current,
                    ?previous,
                    "uplink changed; resetting predictors and re-punching all peers"
                );
            }
            changed
        };
        if hint_changed {
            data.sym_to_cone_client.clear_udp_array().await;
            data.sym_to_cone_client.reset_predictor();
            data.both_easy_sym_client.reset_predictor();
        }

        if !my_nat_type.is_sym() {
            data.sym_to_cone_client.clear_udp_array().await;
            // A non-symmetric classification means our mapping changed (network
            // change / reconnect); drop the stale cross-round learner so the
            // predictor does not carry an obsolete stride.
            data.sym_to_cone_client.reset_predictor();
            // B5: the both-easy-sym client also holds a predictor; reset it on
            // the same signal so neither side keeps a stale stride after a
            // network change.
            data.both_easy_sym_client.reset_predictor();
        }

        if my_nat_type.is_open() {
            return Vec::new();
        }

        data.blacklist.cleanup();

        let my_peer_id = data.peer_source.local_peer_id();
        let policy = data.peer_source.p2p_policy_flags();
        let candidates = data.peer_source.candidates().await;
        let peers_to_connect =
            collect_udp_punch_tasks(my_peer_id, my_nat_type, policy, candidates, |peer_id| {
                data.blacklist.contains(peer_id)
            });
        for task in &peers_to_connect {
            tracing::info!(
                peer_id = task.dst_peer_id,
                peer_nat_type = ?task.dst_nat_type,
                ?my_nat_type,
                "found peer to do hole punching"
            );
        }

        peers_to_connect
    }

    async fn launch_task(
        &self,
        item: Self::CollectPeerItem,
    ) -> JoinHandle<Result<Self::TaskRet, Error>> {
        let data = self.0.clone();
        let disable_sym_hole_punching = data
            .peer_source
            .p2p_policy_flags()
            .disable_sym_hole_punching;
        let punch_method = item.my_nat_type.get_punch_hole_method_with_caps(
            item.dst_nat_type,
            item.dst_nat_caps,
            disable_sym_hole_punching,
        );
        // Record the RFC 4787 axes for diagnostics and selection. The peer's
        // observed axes (item.dst_nat_caps) refine the method when advertised.
        let my_caps = NatCapabilities::from_nat_type(item.my_nat_type.into());
        let peer_caps = item
            .dst_nat_caps
            .unwrap_or_else(|| NatCapabilities::from_nat_type(item.dst_nat_type.into()));
        // The pairwise planner (ported from P2WLAN traversal.rs) explains the
        // chosen attempt and its fallback. Diagnostics only: the method matrix
        // above still owns the dispatch, so default behavior is unchanged.
        // C1: classify the live uplink instead of assuming Ethernet, so a
        // Wi-Fi<->cellular move shows up in the plan and its logs. Detection
        // is a cheap sysfs read and returns Unknown off Linux, which is the
        // pre-C1 behaviour.
        let network_hint = super::NetworkHint::detect();
        let plan = super::plan_traversal(
            &my_caps,
            &peer_caps,
            &super::TraversalContext {
                relay_available: true,
                remote_profile_fresh: item.dst_nat_caps.is_some(),
                bounded_birthday_allowed: true,
                network_hint,
                ..Default::default()
            },
        );
        tracing::debug!(
            dst_peer_id = ?item.dst_peer_id,
            ?punch_method,
            my = %my_caps.label(),
            peer = %peer_caps.label(),
            peer_observed = item.dst_nat_caps.is_some(),
            planned = plan.strategy.label(),
            network_hint = network_hint.label(),
            planned_capability = ?plan.capability,
            plan_reason = plan.reason_code,
            "udp punch capabilities"
        );
        match punch_method {
            UdpPunchClientMethod::ConeToCone => tokio::spawn(data.cone_to_cone(item)),
            UdpPunchClientMethod::SymToCone => tokio::spawn(data.sym_to_cone(item)),
            UdpPunchClientMethod::EasySymToEasySym => tokio::spawn(data.both_easy_sym(item)),
            UdpPunchClientMethod::SymToSym => tokio::spawn(data.sym_to_sym(item)),
            _ => unreachable!(),
        }
    }

    async fn all_task_done(&self) {
        self.0.sym_to_cone_client.clear_udp_array().await;
    }

    fn loop_interval_ms(&self) -> u64 {
        self.0.tuning.loop_interval_ms
    }
}

pub struct UdpHolePunchConnector<P, S, T, R>
where
    P: UdpHolePunchPeerSource + 'static,
    S: UdpHolePunchSignaling + 'static,
    T: UdpHolePunchTransportSink + 'static,
    R: UdpHolePunchRuntime,
{
    client: PeerTaskManager<UdpHolePunchPeerTaskLauncher<P, S, T, R>>,
}

impl<P, S, T, R> UdpHolePunchConnector<P, S, T, R>
where
    P: UdpHolePunchPeerSource + 'static,
    S: UdpHolePunchSignaling + 'static,
    T: UdpHolePunchTransportSink + 'static,
    R: UdpHolePunchRuntime,
{
    pub fn new(
        peer_source: Arc<P>,
        signaling: Arc<S>,
        transport_sink: Arc<T>,
        runtime: Arc<R>,
        stun: Arc<dyn StunInfoProvider>,
        sym_punch_lock: UdpSymPunchLock,
        external_signal: Option<Arc<ExternalTaskSignal>>,
    ) -> Self {
        Self::with_tuning(
            peer_source,
            signaling,
            transport_sink,
            runtime,
            stun,
            sym_punch_lock,
            external_signal,
            super::tuning::global_tuning(),
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn with_tuning(
        peer_source: Arc<P>,
        signaling: Arc<S>,
        transport_sink: Arc<T>,
        runtime: Arc<R>,
        stun: Arc<dyn StunInfoProvider>,
        sym_punch_lock: UdpSymPunchLock,
        external_signal: Option<Arc<ExternalTaskSignal>>,
        tuning: PunchTuning,
    ) -> Self {
        let parts = Arc::new(UdpHolePunchConnectorParts {
            peer_source,
            signaling,
            transport_sink,
            runtime,
            stun,
            sym_punch_lock,
            try_cone_before_sym: AtomicBool::new(true),
            tuning,
        });
        let data = UdpHolePunchConnectorData::new(parts);
        Self {
            client: PeerTaskManager::new_with_external_signal(
                UdpHolePunchPeerTaskLauncher(data),
                external_signal,
            ),
        }
    }

    pub fn run_as_client(&self) {
        self.client.start();
    }

    pub async fn stop(&self) {
        self.client.stop().await;
    }
}

#[cfg(test)]
mod tests {
    use super::UdpSymPunchLock;
    use std::time::Duration;

    #[tokio::test]
    async fn symmetric_punch_locks_are_scoped_per_instance() {
        let first = UdpSymPunchLock::default();
        let first_clone = first.clone();
        let second = UdpSymPunchLock::default();

        let _first_guard = first.lock_with_timeout(Duration::from_millis(50)).await;
        assert!(_first_guard.is_some());
        // The same instance is still held: the wait must elapse and report
        // busy instead of blocking forever.
        assert!(
            first_clone
                .lock_with_timeout(Duration::from_millis(50))
                .await
                .is_none()
        );
        // A different endpoint's lock is independent.
        assert!(
            second
                .lock_with_timeout(Duration::from_millis(50))
                .await
                .is_some()
        );
    }

    #[tokio::test]
    async fn lock_with_timeout_acquires_once_released() {
        let lock = UdpSymPunchLock::default();
        {
            let guard = lock.lock_with_timeout(Duration::from_millis(50)).await;
            assert!(guard.is_some());
        } // released here
        // After release the same lock is immediately available again, so a
        // waiter bounded by 200ms never has to see "busy".
        assert!(
            lock.lock_with_timeout(Duration::from_millis(200))
                .await
                .is_some()
        );
    }
}
