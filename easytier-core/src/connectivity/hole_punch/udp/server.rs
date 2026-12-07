use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Context;
use crossbeam_utils::atomic::AtomicCell;
use quanta::Instant;
use rand::{Rng, seq::SliceRandom as _};
use tokio::{
    sync::{Mutex, RwLock, RwLockReadGuard},
    task::JoinSet,
};
use tokio_util::task::AbortOnDropHandle;

use crate::{
    connectivity::{hole_punch::port_mapping::UdpPortMappingLease, stun::StunInfoProvider},
    packet::{HOLE_PUNCH_PACKET_BODY_LEN, new_hole_punch_packet},
    socket::{ListenerConnectionCounter, udp::VirtualUdpSocket},
};

use super::{
    ExchangeHardHardPlan, ExchangeHardHardPlanResponse, PunchTuning, ReusableUdpPunchListener,
    SelectPunchListener, SelectPunchListenerResponse, SendPunchPacketBothEasySym,
    SendPunchPacketBothEasySymResponse, SendPunchPacketCone, SendPunchPacketEasySym,
    SendPunchPacketHardSym, SendPunchPacketHardSymResponse, UdpHolePunchInbound,
    UdpHolePunchRuntime, UdpHolePunchSignalError, UdpHolePunchTransportSink,
    UdpPunchConnectorLayer, UdpPunchListener, UdpSocketArray, UdpSymPunchLock,
    can_reuse_port_mapping_listener, can_reuse_public_listener,
    select_reusable_port_mapping_listener_idx, select_reusable_public_listener_idx,
    should_create_public_listener, should_retry_public_listener_selection,
};

// Selection precedes local socket/STUN preparation. Match the listener's
// selection lifetime so abandoned preparations expire without per-RPC tasks.
const PREPARED_CONE_PUNCH_TIMEOUT: Duration = Duration::from_secs(30);

// How long a symmetric punch request waits for the single `sym_punch_lock`
// before being refused. The lock serialises three different RPC entry points
// (hard-sym / easy-sym / both-easy-sym) for one endpoint, so a concurrent
// request previously got an immediate `RemoteRejected("sym punch lock is
// busy")`. Measured in nat-sim: 2183 refusals on one side in one 70s run.
// Waiting briefly lets the in-flight punch finish instead of losing the round;
// the value matches the symmetric RPC timeout budget so we never outlive the
// caller.
const SYM_PUNCH_LOCK_WAIT: Duration = Duration::from_millis(200);

pub struct SelectedUdpPunchListener<S> {
    /// Kept for listener-selection side effects and tests; production callers
    /// only consume `mapped_addr`.
    ///
    /// Non-algorithm: diagnostic/selection field (governance/② layer).
    #[allow(dead_code)]
    pub socket: Arc<S>,
    pub mapped_addr: SocketAddr,
    /// The selected listener's session layer as a connector, so the sweep can
    /// complete a handshake from the socket a peer punches (strict alignment).
    pub connector: Arc<dyn UdpPunchConnectorLayer>,
}

pub struct UdpHolePunchServer<R, T>
where
    R: UdpHolePunchRuntime,
    T: UdpHolePunchTransportSink + 'static,
{
    sym_punch_lock: UdpSymPunchLock,
    common: Arc<UdpHolePunchServerCommon<R, T>>,
    both_easy_sym_server: UdpBothEasySymPunchServer<R, T>,
    stun: Arc<dyn StunInfoProvider>,
    shuffled_port_vec: Arc<Vec<u16>>,
    admission: RwLock<()>,
    stopping: AtomicBool,
    tuning: PunchTuning,
}

impl<R, T> UdpHolePunchServer<R, T>
where
    R: UdpHolePunchRuntime,
    T: UdpHolePunchTransportSink + 'static,
{
    pub fn new(
        runtime: Arc<R>,
        stun: Arc<dyn StunInfoProvider>,
        transport_sink: Arc<T>,
        sym_punch_lock: UdpSymPunchLock,
    ) -> Self {
        Self::with_tuning(
            runtime,
            stun,
            transport_sink,
            sym_punch_lock,
            super::tuning::global_tuning(),
        )
    }

    pub fn with_tuning(
        runtime: Arc<R>,
        stun: Arc<dyn StunInfoProvider>,
        transport_sink: Arc<T>,
        sym_punch_lock: UdpSymPunchLock,
        tuning: PunchTuning,
    ) -> Self {
        let common = Arc::new(UdpHolePunchServerCommon::new(
            runtime.clone(),
            stun.clone(),
            transport_sink.clone(),
        ));
        let both_easy_sym_common = Arc::new(UdpHolePunchServerCommon::new(
            runtime,
            stun.clone(),
            transport_sink,
        ));
        let both_easy_sym_server = UdpBothEasySymPunchServer::new(both_easy_sym_common);
        let mut shuffled_port_vec: Vec<u16> = (1..=super::openp2p::PERM_PORT_SPACE).collect();
        shuffled_port_vec.shuffle(&mut rand::thread_rng());
        // OpenP2P probes `randPorts[i] + 2`; translate the whole permutation so
        // each candidate also covers the immediate successor allocations.
        let shuffled_port_vec = super::openp2p::offset_ports(&shuffled_port_vec);

        Self {
            sym_punch_lock,
            common,
            both_easy_sym_server,
            stun,
            shuffled_port_vec: Arc::new(shuffled_port_vec),
            admission: RwLock::new(()),
            stopping: AtomicBool::new(true),
            tuning,
        }
    }

    pub async fn start(&self) {
        let _admission = self.admission.write().await;
        if !self.stopping.load(Ordering::Acquire) {
            return;
        }
        self.stop_inner().await;
        self.common.start().await;
        self.both_easy_sym_server.common.start().await;
        self.stopping.store(false, Ordering::Release);
    }

    pub fn begin_stop(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    /// Ensure this endpoint has a published punch listener and return its
    /// advertised endpoint.
    pub async fn ensure_local_punch_listener(&self) -> Option<SocketAddr> {
        self.common.ensure_local_punch_listener().await
    }
    pub async fn stop(&self) {
        self.begin_stop();
        let _admission = self.admission.write().await;
        self.stopping.store(true, Ordering::Release);
        self.stop_inner().await;
    }

    async fn stop_inner(&self) {
        self.both_easy_sym_server.stop().await;
        self.both_easy_sym_server.common.stop().await;
        self.common.stop().await;
    }

    async fn admit(&self) -> Result<RwLockReadGuard<'_, ()>, UdpHolePunchSignalError> {
        if self.stopping.load(Ordering::Acquire) {
            return Err(UdpHolePunchSignalError::Transport(
                "udp hole punch server is stopping".into(),
            ));
        }
        let guard = self.admission.read().await;
        if self.stopping.load(Ordering::Acquire) {
            return Err(UdpHolePunchSignalError::Transport(
                "udp hole punch server is stopping".into(),
            ));
        }
        Ok(guard)
    }

    fn busy_signal_error() -> UdpHolePunchSignalError {
        UdpHolePunchSignalError::RemoteRejected("sym punch lock is busy".into())
    }

    fn anyhow_to_signal_error(error: anyhow::Error) -> UdpHolePunchSignalError {
        UdpHolePunchSignalError::RemoteRejected(error.to_string())
    }

    async fn send_punch_packet_easy_sym_inner(
        &self,
        request: SendPunchPacketEasySym,
    ) -> anyhow::Result<()> {
        tracing::info!("send_punch_packet_easy_sym start");

        let listener = self
            .common
            .find_listener(&request.listener_mapped_addr)
            .await
            .ok_or(anyhow::anyhow!(
                "send_punch_packet_easy_sym failed to find listener"
            ))?;

        if request.public_ips.is_empty() {
            tracing::warn!("send_punch_packet_easy_sym got zero len public ip");
            anyhow::bail!("send_punch_packet_easy_sym got zero len public ip");
        }

        let base_port_num = request.base_port_num;
        anyhow::ensure!(
            (1..=u16::MAX as u32).contains(&base_port_num),
            "send_punch_packet_easy_sym invalid base port"
        );
        let max_port_num = request.max_port_num.max(1);
        let port_start = if request.is_incremental {
            base_port_num.saturating_add(1)
        } else {
            base_port_num.saturating_sub(max_port_num).max(1)
        };
        let port_end = if request.is_incremental {
            base_port_num
                .saturating_add(max_port_num)
                .min(u16::MAX as u32)
        } else {
            base_port_num.saturating_sub(1)
        };

        if port_end < port_start {
            anyhow::bail!("send_punch_packet_easy_sym invalid port range");
        }

        // A6: when the requester advertises the stride it observed, prefer the
        // stride-spaced candidates over the flat window. This is the receiver
        // side of `observe_advertised_step`: instead of spending the whole
        // +/- window, walk outwards in multiples of the peer's real stride,
        // which is what the port model would have derived after a few rounds.
        // Absent (legacy peer) -> unchanged behaviour below.
        let stride_ports: Vec<u16> = match request.advertised_step {
            Some(step) if step.unsigned_abs() > 0 => {
                let step = i32::from(step);
                let mut out = Vec::new();
                out.push(base_port_num as u16);
                let mut k: i32 = 1;
                while out.len() < max_port_num as usize && k <= i32::from(max_port_num as u16) {
                    for mul in [k, -k] {
                        let cand = base_port_num as i32 + step * mul;
                        if (1..=u16::MAX as i32).contains(&cand) {
                            let c = cand as u16;
                            if !out.contains(&c) {
                                out.push(c);
                            }
                        }
                    }
                    k += 1;
                }
                out
            }
            _ => Vec::new(),
        };

        // Prefer the requester's model-predicted candidate list (ranked) when
        // present; otherwise fall back to the base +/- max_port_num scan. The
        // predicted list already encodes the stride/direction/consumption the
        // port model learned, which a flat window cannot.
        let ports = if !request.predicted_ports.is_empty() {
            let mut ports = request.predicted_ports.clone();
            ports.retain(|port| *port != 0);
            ports.dedup();
            anyhow::ensure!(
                !ports.is_empty(),
                "send_punch_packet_easy_sym empty predicted ports"
            );
            ports
        } else if !stride_ports.is_empty() {
            tracing::debug!(
                ?stride_ports,
                advertised_step = request.advertised_step,
                "send_punch_packet_easy_sym using advertised-stride candidates"
            );
            stride_ports
        } else {
            (port_start..=port_end)
                .map(|port| port as u16)
                .collect::<Vec<_>>()
        };
        tracing::debug!(
            ?ports,
            public_ips = ?request.public_ips,
            predicted = !request.predicted_ports.is_empty(),
            "send_punch_packet_easy_sym send to ports"
        );

        for pass in 0..2 {
            if pass > 0 {
                // Pause one sweep interval between the two passes so the two
                // passes are not collapsed into one burst (ported
                // `sweep_interval`).
                crate::foundation::time::sleep(super::hard_hard::sweep_interval()).await;
            }
            send_symmetric_hole_punch_packet(
                &ports,
                listener.clone(),
                request.transaction_id,
                &request.public_ips,
                0,
                ports.len(),
            )
            .await
            .with_context(|| "failed to send symmetric hole punch packet")?;
        }

        Ok(())
    }

    async fn send_punch_packet_hard_sym_inner(
        &self,
        request: SendPunchPacketHardSym,
    ) -> anyhow::Result<SendPunchPacketHardSymResponse> {
        tracing::info!("try_punch_symmetric start");

        let listener = self
            .common
            .find_listener(&request.listener_mapped_addr)
            .await
            .ok_or(anyhow::anyhow!(
                "send_punch_packet_for_cone failed to find listener"
            ))?;

        if request.public_ips.is_empty() {
            tracing::warn!("try_punch_symmetric got zero len public ip");
            anyhow::bail!("try_punch_symmetric got zero len public ip");
        }

        let last_port_index = request.port_index as usize;
        let round = request.round.max(1);
        // Rendezvous lead: the requester starts immediately; the responder waits
        // this lead so both send windows overlap. Both sides run the same sweep,
        // so a few hundred ms of alignment materially widens the intersection.
        if request.start_delay_ms > 0 {
            crate::foundation::time::sleep(if request.start_delay_ms > 5000 {
                std::time::Duration::from_millis(5000)
            } else {
                std::time::Duration::from_millis(request.start_delay_ms as u64)
            })
            .await;
        }
        let mut max_k2: u32 = rand::thread_rng()
            .gen_range(self.tuning.hard_sym_scan_min..self.tuning.hard_sym_scan_max);
        if round > 2 {
            max_k2 = (max_k2 * 2 / round).max(self.tuning.max_k1_for_random_hard_sym);
        }
        // Never exceed the OpenP2P-scale handshake budget for one round
        // (ported `SYMMETRIC_HANDSHAKE_NUM`).
        max_k2 = max_k2.min(super::openp2p::SYMMETRIC_HANDSHAKE_NUM);

        // Prefer the requester's ranked prediction window when it advertised
        // one (P2WLAN `Predictable` / fixed-step two-phase ordering): the
        // responder sweeps the exact window instead of the blind full pool.
        let predicted: Vec<u16> = request
            .predicted_ports
            .iter()
            .copied()
            .filter(|port| *port != 0)
            .collect();
        // Two-phase fixed-step pairing (ported `fixed_step_rendezvous_targets`):
        // the responder sweeps the requester's advertised window in mirrored
        // order so the two outward scans cross instead of colliding. The helper
        // validates the window shape (`local` is only a shape reference); this
        // responder has no multi-port window of its own, so the requester's
        // advertised window is used as both the reference and the reordered set.
        // Applied only to a complete fixed-step window (>= 3 ports); otherwise
        // the original order is kept.
        let predicted = if predicted.len() >= 3 {
            if let Some(ip) = request.public_ips.first() {
                let window: Vec<SocketAddr> = predicted
                    .iter()
                    .map(|port| SocketAddr::V4(SocketAddrV4::new(*ip, *port)))
                    .collect();
                super::hard_hard::fixed_step_rendezvous_targets(
                    &window,
                    &window,
                    true,
                    !request.round.is_multiple_of(2),
                )
                .map(|reordered| reordered.iter().map(|addr| addr.port()).collect())
                .unwrap_or(predicted)
            } else {
                predicted
            }
        } else {
            predicted
        };
        let (ports, budget): (&[u16], usize) = if !predicted.is_empty() {
            (&predicted, predicted.len())
        } else {
            (&self.shuffled_port_vec, max_k2 as usize)
        };
        tracing::debug!(
            predicted = !predicted.is_empty(),
            window = ports.len(),
            budget,
            "hard-sym responder sweep"
        );

        let mut next_port_index = 0;
        for _ in 0..2 {
            next_port_index = send_symmetric_hole_punch_packet(
                ports,
                listener.clone(),
                request.transaction_id,
                &request.public_ips,
                last_port_index,
                budget,
            )
            .await
            .with_context(|| "failed to send symmetric hole punch packet randomly")?;
        }

        Ok(SendPunchPacketHardSymResponse {
            next_port_index: next_port_index as u32,
        })
    }
}

#[async_trait::async_trait]
impl<R, T> UdpHolePunchInbound for UdpHolePunchServer<R, T>
where
    R: UdpHolePunchRuntime,
    T: UdpHolePunchTransportSink + 'static,
{
    async fn select_punch_listener(
        &self,
        request: SelectPunchListener,
    ) -> Result<SelectPunchListenerResponse, UdpHolePunchSignalError> {
        let _admission = self.admit().await?;
        let selected = self
            .common
            .select_listener(request.force_new, request.prefer_port_mapping)
            .await
            .ok_or_else(|| {
                UdpHolePunchSignalError::RemoteRejected("no listener available".into())
            })?;

        // Publish the endpoint we just handed to the requester, *and* its
        // socket, in one atomic step. That listener is the only mapping the peer
        // will punch, so the local connector must warm exactly it and sweep from
        // the same socket; a fresh socket would carry a different NAT mapping,
        // whose replies strict filtering drops.
        self.common
            .runtime
            .set_primary_punch_listener(selected.mapped_addr, selected.socket.clone())
            .await;
        self.common
            .runtime
            .set_primary_punch_connector(selected.connector.clone())
            .await;
        tracing::debug!(
            primary = ?selected.mapped_addr,
            "select_punch_listener published primary listener"
        );

        if let Some(transaction_id) = request.transaction_id {
            self.common
                .prepare_hole_punch(&selected.mapped_addr, transaction_id)
                .await
                .map_err(Self::anyhow_to_signal_error)?;
        }

        // Warm the listener's NAT mapping toward the requester. The listener's
        // mapping was created by its own STUN probe, so under strict
        // address+port-dependent filtering it only admits replies from the STUN
        // server; the requester's punches would all be dropped. One datagram
        // out to the requester re-points the mapping at it, which is what makes
        // strict-filtered punches land -- without weakening any filter.
        if let Some(requester) = request.requester_mapped_addr {
            self.common
                .warm_listener_toward(&selected.mapped_addr, requester)
                .await;
        }

        Ok(SelectPunchListenerResponse {
            listener_mapped_addr: selected.mapped_addr,
            transaction_id: request.transaction_id,
        })
    }

    async fn send_punch_packet_cone(
        &self,
        request: SendPunchPacketCone,
    ) -> Result<(), UdpHolePunchSignalError> {
        let _admission = self.admit().await?;
        let (listener, observer) = self
            .common
            .observe_hole_punch(&request.listener_mapped_addr, request.transaction_id)
            .await
            .map_err(Self::anyhow_to_signal_error)?;
        send_cone_hole_punch_packets(listener, &request, observer)
            .await
            .map_err(Self::anyhow_to_signal_error)
    }

    async fn send_punch_packet_hard_sym(
        &self,
        request: SendPunchPacketHardSym,
    ) -> Result<SendPunchPacketHardSymResponse, UdpHolePunchSignalError> {
        let _admission = self.admit().await?;
        let _locked = self
            .sym_punch_lock
            .lock_with_timeout(SYM_PUNCH_LOCK_WAIT)
            .await
            .ok_or_else(Self::busy_signal_error)?;
        self.send_punch_packet_hard_sym_inner(request)
            .await
            .map_err(Self::anyhow_to_signal_error)
    }

    async fn send_punch_packet_easy_sym(
        &self,
        request: SendPunchPacketEasySym,
    ) -> Result<(), UdpHolePunchSignalError> {
        let _admission = self.admit().await?;
        let _locked = self
            .sym_punch_lock
            .lock_with_timeout(SYM_PUNCH_LOCK_WAIT)
            .await
            .ok_or_else(Self::busy_signal_error)?;
        self.send_punch_packet_easy_sym_inner(request)
            .await
            .map_err(Self::anyhow_to_signal_error)
    }

    async fn send_punch_packet_both_easy_sym(
        &self,
        request: SendPunchPacketBothEasySym,
    ) -> Result<SendPunchPacketBothEasySymResponse, UdpHolePunchSignalError> {
        let _admission = self.admit().await?;
        let _locked = self
            .sym_punch_lock
            .lock_with_timeout(SYM_PUNCH_LOCK_WAIT)
            .await
            .ok_or_else(Self::busy_signal_error)?;
        self.both_easy_sym_server
            .send_punch_packet_both_easy_sym(request)
            .await
            .map_err(Self::anyhow_to_signal_error)
    }

    async fn exchange_hard_hard_plan(
        &self,
        request: ExchangeHardHardPlan,
    ) -> Result<ExchangeHardHardPlanResponse, UdpHolePunchSignalError> {
        // Drive the ported Hard↔Hard responder state machine (Offer->Answer,
        // Ready->ReadyAck, Sync->SyncAck). Unknown/malformed tokens decline
        // with an empty reply so the peer keeps the legacy sweep.
        let caps = self.stun.get_stun_info();
        let my_caps = crate::connectivity::hole_punch::udp::NatCapabilities::from_stun_info(&caps);
        let my_model = match my_caps.allocation {
            crate::connectivity::hole_punch::udp::AllocationBehavior::Sequential => "fixed_step",
            crate::connectivity::hole_punch::udp::AllocationBehavior::SequentialReverse => "linear",
            crate::connectivity::hole_punch::udp::AllocationBehavior::Random => "high_entropy",
            _ => "unknown",
        }
        .to_string();
        let local = crate::connectivity::hole_punch::udp::HardHardOfferParameters {
            socket_count: 8,
            prediction_count: crate::connectivity::hole_punch::udp::HARD_HARD_MAX_PREDICTION_TARGETS
                as u8,
            anchor_port: 0,
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        // Reject a token that is not in the reserved Hard↔Hard namespace early
        // (ported `HardHardCoordination::looks_like`), so an unrelated token is
        // never fed into the parser.
        if !crate::connectivity::hole_punch::udp::HardHardCoordination::looks_like(&request.token) {
            return Ok(ExchangeHardHardPlanResponse {
                token: String::new(),
                epoch_ms: request.epoch_ms,
                candidates: Vec::new(),
            });
        }
        let answer = crate::connectivity::hole_punch::udp::hard_hard_respond(
            &request.token,
            local,
            my_caps.confidence,
            my_model,
            now_ms,
            &[],
        );
        // B2: advertise our own candidate window in the answer so the initiator
        // can record how many peer endpoints its sweep must cover. This is the
        // responder-side half of P2WLAN's `agreement.rs` `remote_prediction`
        // (the initiator stores what we return here). An empty list (no STUN
        // mapping yet) simply leaves the initiator's accounting at zero, which
        // is the pre-B2 behaviour.
        let candidates = match self.stun.get_udp_port_mapping(0).await {
            Ok(mapped) => {
                let mut out = Vec::new();
                for ip in crate::connectivity::hole_punch::udp::local_ipv4_interfaces() {
                    out.push(std::net::SocketAddr::new(ip, mapped.port()));
                }
                out.push(mapped);
                out
            }
            Err(_) => Vec::new(),
        };
        Ok(ExchangeHardHardPlanResponse {
            token: answer.unwrap_or_default(),
            // Echo the requester's deadline so it can verify tolerance
            // (ported `response_deadline_matches`).
            epoch_ms: request.epoch_ms,
            candidates,
        })
    }
}

type UdpPunchListenerRecords<S> = Arc<Mutex<Vec<Arc<UdpPunchListenerRecord<S>>>>>;

pub struct UdpHolePunchServerCommon<R, T>
where
    R: UdpHolePunchRuntime,
    T: UdpHolePunchTransportSink + 'static,
{
    runtime: Arc<R>,
    stun: Arc<dyn StunInfoProvider>,
    transport_sink: Arc<T>,
    listeners: UdpPunchListenerRecords<R::Socket>,
    pending: UdpPunchListenerRecords<R::Socket>,
    retiring: UdpPunchListenerRecords<R::Socket>,
    cleanup_task: Mutex<Option<AbortOnDropHandle<()>>>,
}

impl<R, T> UdpHolePunchServerCommon<R, T>
where
    R: UdpHolePunchRuntime,
    T: UdpHolePunchTransportSink + 'static,
{
    pub fn new(runtime: Arc<R>, stun: Arc<dyn StunInfoProvider>, transport_sink: Arc<T>) -> Self {
        let listeners = Arc::new(Mutex::new(Vec::new()));

        Self {
            runtime,
            stun,
            transport_sink,
            listeners,
            pending: Arc::new(Mutex::new(Vec::new())),
            retiring: Arc::new(Mutex::new(Vec::new())),
            cleanup_task: Mutex::new(None),
        }
    }

    pub async fn start(&self) {
        let mut task_slot = self.cleanup_task.lock().await;
        if task_slot.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let listeners = self.listeners.clone();
        let retiring = self.retiring.clone();
        task_slot.replace(AbortOnDropHandle::new(tokio::spawn(async move {
            loop {
                crate::foundation::time::sleep(Duration::from_secs(5)).await;
                {
                    let mut retiring = retiring.lock().await;
                    let mut listeners = listeners.lock().await;
                    let mut index = 0;
                    while index < listeners.len() {
                        let listener = &listeners[index];
                        listener.hole_punch_observers.expire_prepared();
                        let active = listener.last_active_time.load().elapsed().as_secs() < 40
                            || listener.last_select_time.load().elapsed().as_secs() < 30;
                        if active {
                            index += 1;
                        } else {
                            retiring.push(listeners.remove(index));
                        }
                    }
                }
                drain_retiring_listeners(retiring.as_ref()).await;
            }
        })));
    }

    pub async fn stop(&self) {
        let mut cleanup_task = self.cleanup_task.lock().await;
        if let Some(cleanup_task) = cleanup_task.as_mut() {
            cleanup_task.abort();
            let _ = cleanup_task.await;
        }
        cleanup_task.take();
        drop(cleanup_task);

        {
            let mut pending = self.pending.lock().await;
            let mut retiring = self.retiring.lock().await;
            let mut listeners = self.listeners.lock().await;
            retiring.extend(std::mem::take(&mut *pending));
            retiring.extend(std::mem::take(&mut *listeners));
        }
        drain_retiring_listeners(self.retiring.as_ref()).await;
    }

    pub async fn add_listener(&self, listener: UdpPunchListener<R::Socket>) {
        let mut listeners = self.listeners.lock().await;
        listeners.push(Arc::new(UdpPunchListenerRecord::new(
            listener,
            self.transport_sink.clone(),
        )));
    }

    /// Ensure this common endpoint has a published punch listener and return
    /// its advertised endpoint.
    pub async fn ensure_local_punch_listener(&self) -> Option<SocketAddr> {
        let selected = self.select_listener(false, true).await?;
        self.runtime
            .set_primary_punch_listener(selected.mapped_addr, selected.socket)
            .await;
        self.runtime
            .set_primary_punch_connector(selected.connector)
            .await;
        Some(selected.mapped_addr)
    }

    async fn track_pending_listener(
        &self,
        listener: UdpPunchListener<R::Socket>,
    ) -> Arc<UdpPunchListenerRecord<R::Socket>> {
        let mut pending = self.pending.lock().await;
        let listener = Arc::new(UdpPunchListenerRecord::new(
            listener,
            self.transport_sink.clone(),
        ));
        pending.push(listener.clone());
        listener
    }

    async fn promote_pending_listener(&self, listener: Arc<UdpPunchListenerRecord<R::Socket>>) {
        let mut pending = self.pending.lock().await;
        let mut listeners = self.listeners.lock().await;
        if let Some(index) = pending
            .iter()
            .position(|candidate| Arc::ptr_eq(candidate, &listener))
        {
            pending.remove(index);
            listeners.push(listener);
        }
    }

    async fn retire_pending_listener(&self, listener: Arc<UdpPunchListenerRecord<R::Socket>>) {
        let mut pending = self.pending.lock().await;
        let mut retiring = self.retiring.lock().await;
        if let Some(index) = pending
            .iter()
            .position(|candidate| Arc::ptr_eq(candidate, &listener))
        {
            retiring.push(pending.remove(index));
        }
    }

    pub async fn find_listener(&self, addr: &SocketAddr) -> Option<Arc<R::Socket>> {
        let listeners = self.listeners.lock().await;

        let listener = listeners
            .iter()
            .find(|listener| listener.mapped_addr == *addr && listener.running.load())?;

        Some(listener.get_socket())
    }

    async fn prepare_hole_punch(
        &self,
        addr: &SocketAddr,
        transaction_id: u32,
    ) -> anyhow::Result<()> {
        let listeners = self.listeners.lock().await;
        let listener = listeners
            .iter()
            .find(|listener| listener.mapped_addr == *addr && listener.running.load())
            .ok_or_else(|| anyhow::anyhow!("failed to find hole-punch listener"))?;
        listener
            .hole_punch_observers
            .prepare(transaction_id, PREPARED_CONE_PUNCH_TIMEOUT)?;
        Ok(())
    }

    /// Send one datagram from the listener to `requester` to bind its mapping.
    ///
    /// Best-effort: a failure here only means the mapping stays pointed at the
    /// STUN server, which is the pre-warm behaviour, so it is logged and
    /// ignored rather than failing the RPC.
    async fn warm_listener_toward(&self, addr: &SocketAddr, requester: SocketAddr) {
        let listeners = self.listeners.lock().await;
        let Some(listener) = listeners
            .iter()
            .find(|listener| listener.mapped_addr == *addr && listener.running.load())
        else {
            tracing::debug!(
                ?addr,
                "warm_listener_toward: listener vanished before warming"
            );
            return;
        };
        // Any payload works: the point is the outbound direction, which is what
        // the NAT records. Use a hole-punch-shaped packet so a peer that is
        // already listening treats it as a probe rather than junk.
        let tid: u32 = rand::random();
        let packet = new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN).into_bytes();
        match listener.socket.send_to(&packet, requester).await {
            Ok(_) => tracing::debug!(?requester, "listener warmed toward requester"),
            Err(err) => tracing::debug!(
                ?requester,
                ?err,
                "warm_listener_toward: send failed; mapping stays on STUN"
            ),
        }
    }

    async fn observe_hole_punch(
        &self,
        addr: &SocketAddr,
        transaction_id: u32,
    ) -> anyhow::Result<(Arc<R::Socket>, crate::socket::udp::UdpHolePunchObserver)> {
        let listeners = self.listeners.lock().await;
        let listener = listeners
            .iter()
            .find(|listener| listener.mapped_addr == *addr && listener.running.load())
            .ok_or_else(|| anyhow::anyhow!("send_punch_packet_for_cone failed to find listener"))?;
        let observer = listener.hole_punch_observers.observe(transaction_id)?;
        Ok((listener.get_socket(), observer))
    }

    pub async fn select_listener(
        &self,
        force_new_listener: bool,
        prefer_port_mapping: bool,
    ) -> Option<SelectedUdpPunchListener<R::Socket>> {
        let mut force_new_listener = force_new_listener;

        loop {
            let (listener_count, has_reusable_listener, has_port_mapping_listener) = {
                let listeners = self.listeners.lock().await;
                let states = listener_reuse_states(listeners.as_slice());
                (
                    states.len(),
                    states.iter().any(can_reuse_public_listener),
                    states.iter().any(can_reuse_port_mapping_listener),
                )
            };
            let should_create = should_create_public_listener(
                listener_count,
                has_reusable_listener,
                has_port_mapping_listener,
                force_new_listener,
                prefer_port_mapping,
            );

            if should_create {
                tracing::warn!(
                    max_listeners = super::max_public_listeners(),
                    "creating udp hole punching listener"
                );
                match self.runtime.create_listener(prefer_port_mapping).await {
                    Ok(listener) => self.add_listener(listener).await,
                    Err(err) => {
                        tracing::warn!(?err, "failed to create udp hole punching listener");
                    }
                }
            }

            let mut listeners = self.listeners.lock().await;
            let listener_count = listeners.len();
            let states = listener_reuse_states(listeners.as_slice());
            let listener_idx = if prefer_port_mapping {
                select_reusable_port_mapping_listener_idx(&states)
                    .or_else(|| {
                        if should_create && states.last().is_some_and(can_reuse_public_listener) {
                            Some(states.len() - 1)
                        } else {
                            None
                        }
                    })
                    .or_else(|| select_reusable_public_listener_idx(&states))
            } else if should_create {
                listeners.len().checked_sub(1)
            } else {
                select_reusable_public_listener_idx(&states)
            };

            let Some(listener_idx) = listener_idx else {
                tracing::warn!(
                    ?force_new_listener,
                    ?prefer_port_mapping,
                    listener_count,
                    max_listeners = super::max_public_listeners(),
                    "no available udp hole punching listener with mapped address"
                );
                if should_retry_public_listener_selection(
                    force_new_listener,
                    listener_count,
                    prefer_port_mapping,
                    has_port_mapping_listener,
                ) {
                    force_new_listener = true;
                    continue;
                }
                return None;
            };

            let listener = &mut listeners[listener_idx];
            if !can_reuse_public_listener(&listener.reuse_state()) {
                tracing::warn!(
                    ?force_new_listener,
                    ?prefer_port_mapping,
                    listener_count,
                    max_listeners = super::max_public_listeners(),
                    "selected udp hole punching listener is not reusable"
                );
                return None;
            }

            return Some(SelectedUdpPunchListener {
                socket: listener.get_socket(),
                mapped_addr: listener.mapped_addr,
                connector: listener.connector.clone(),
            });
        }
    }
}

struct UdpPunchListenerRecord<S> {
    socket: Arc<S>,
    hole_punch_observers: crate::socket::udp::UdpHolePunchObserverRegistry,
    tasks: Mutex<JoinSet<()>>,
    connection_tasks: Arc<Mutex<JoinSet<()>>>,
    running: Arc<AtomicCell<bool>>,
    mapped_addr: SocketAddr,
    has_port_mapping_lease: bool,
    _port_mapping_lease: Option<Box<dyn UdpPortMappingLease>>,
    conn_counter: Arc<dyn ListenerConnectionCounter>,
    connector: Arc<dyn UdpPunchConnectorLayer>,

    _listen_time: Instant,
    last_select_time: AtomicCell<Instant>,
    last_active_time: Arc<AtomicCell<Instant>>,
}

impl<S> UdpPunchListenerRecord<S>
where
    S: VirtualUdpSocket + 'static,
{
    fn new<T>(listener: UdpPunchListener<S>, transport_sink: Arc<T>) -> Self
    where
        T: UdpHolePunchTransportSink + 'static,
    {
        let UdpPunchListener {
            socket,
            hole_punch_observers,
            mapped_addr,
            conn_counter,
            mut acceptor,
            connector,
            port_mapping_lease,
        } = listener;

        let running = Arc::new(AtomicCell::new(true));
        let running_clone = running.clone();
        let mut tasks = JoinSet::new();
        let connection_tasks = Arc::new(Mutex::new(JoinSet::new()));
        let accept_connection_tasks = connection_tasks.clone();

        tasks.spawn(async move {
            while let Ok(socket) = acceptor.accept().await {
                tracing::warn!(?socket, "udp hole punching listener got peer connection");
                let (connected, requested_url) = socket.into_connected();
                let transport_sink = transport_sink.clone();
                let mut connection_tasks = accept_connection_tasks.lock().await;
                while connection_tasks.try_join_next().is_some() {}
                connection_tasks.spawn(async move {
                    if let Err(err) = transport_sink
                        .add_server_transport(connected, requested_url)
                        .await
                    {
                        tracing::error!(
                            ?err,
                            "failed to upgrade or add server UDP hole-punch transport"
                        );
                    }
                });
            }

            running_clone.store(false);
        });

        let last_active_time = Arc::new(AtomicCell::new(Instant::now()));
        let conn_counter_clone = conn_counter.clone();
        let last_active_time_clone = last_active_time.clone();
        tasks.spawn(async move {
            loop {
                crate::foundation::time::sleep(Duration::from_secs(5)).await;
                if conn_counter_clone.get().unwrap_or(0) != 0 {
                    last_active_time_clone.store(Instant::now());
                }
            }
        });

        tracing::warn!(?mapped_addr, "udp hole punching listener started");

        Self {
            socket,
            hole_punch_observers,
            tasks: Mutex::new(tasks),
            connection_tasks,
            running,
            mapped_addr,
            has_port_mapping_lease: port_mapping_lease.is_some(),
            _port_mapping_lease: port_mapping_lease,
            conn_counter,
            connector,

            _listen_time: Instant::now(),
            last_select_time: AtomicCell::new(Instant::now()),
            last_active_time,
        }
    }

    fn get_socket(&self) -> Arc<S> {
        self.last_select_time.store(Instant::now());
        self.socket.clone()
    }

    fn conn_count(&self) -> usize {
        self.conn_counter.get().unwrap_or(0) as usize
    }

    fn reuse_state(&self) -> ReusableUdpPunchListener {
        ReusableUdpPunchListener {
            running: self.running.load(),
            mapped_addr: self.mapped_addr,
            has_port_mapping_lease: self.has_port_mapping_lease,
            last_active_time: self.last_active_time.load(),
        }
    }

    async fn stop(&self) {
        let mut tasks = self.tasks.lock().await;
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        drop(tasks);

        let mut connection_tasks = self.connection_tasks.lock().await;
        connection_tasks.abort_all();
        while connection_tasks.join_next().await.is_some() {}
        self.running.store(false);
    }
}

async fn drain_retiring_listeners<S>(retiring: &Mutex<Vec<Arc<UdpPunchListenerRecord<S>>>>)
where
    S: VirtualUdpSocket + 'static,
{
    loop {
        let listener = retiring.lock().await.first().cloned();
        let Some(listener) = listener else {
            return;
        };
        listener.stop().await;
        let mut retiring = retiring.lock().await;
        if let Some(index) = retiring
            .iter()
            .position(|candidate| Arc::ptr_eq(candidate, &listener))
        {
            retiring.remove(index);
        }
    }
}

fn listener_reuse_states<S>(
    listeners: &[Arc<UdpPunchListenerRecord<S>>],
) -> Vec<ReusableUdpPunchListener>
where
    S: VirtualUdpSocket + 'static,
{
    listeners
        .iter()
        .map(|listener| listener.reuse_state())
        .collect()
}

pub async fn send_cone_hole_punch_packets<S>(
    udp: Arc<S>,
    request: &SendPunchPacketCone,
    mut observer: crate::socket::udp::UdpHolePunchObserver,
) -> anyhow::Result<()>
where
    S: VirtualUdpSocket + 'static,
{
    let dest_ip = request.dest_addr.ip();
    if dest_ip.is_unspecified() || dest_ip.is_multicast() {
        anyhow::bail!(
            "send_punch_packet_for_cone dest_ip is malformed: {:?}",
            request
        );
    }

    let udp = udp.as_ref();
    let send_batch = |dest_addr| async move {
        for _ in 0..request.packet_count_per_batch {
            let udp_packet =
                new_hole_punch_packet(request.transaction_id, HOLE_PUNCH_PACKET_BODY_LEN);
            if let Err(err) = udp.send_to(&udp_packet.into_bytes(), dest_addr).await {
                tracing::error!(
                    ?err,
                    ?dest_addr,
                    "failed to send hole punch packet to dest addr"
                );
            }
        }
    };
    let mut observed_addr = observer.source_addr();
    for _ in 0..request.packet_batch_count {
        tracing::info!(?request, "sending hole punching packet");

        send_batch(request.dest_addr).await;
        if let Some(addr) = observed_addr.filter(|addr| *addr != request.dest_addr) {
            send_batch(addr).await;
        }
        let interval = crate::foundation::time::sleep(Duration::from_millis(
            request.packet_interval_ms as u64,
        ));
        tokio::pin!(interval);
        if observed_addr.is_none() {
            tokio::select! {
                _ = &mut interval => {}
                addr = observer.wait_for_source_addr() => {
                    let addr = addr?;
                    observed_addr = Some(addr);
                    if addr != request.dest_addr {
                        send_batch(addr).await;
                    }
                    interval.await;
                }
            }
        } else {
            interval.await;
        }
    }

    Ok(())
}

#[tracing::instrument(err, ret(level = tracing::Level::DEBUG), skip(ports, udp))]
pub async fn send_symmetric_hole_punch_packet<S>(
    ports: &[u16],
    udp: Arc<S>,
    transaction_id: u32,
    public_ips: &[Ipv4Addr],
    port_start_idx: usize,
    max_packets: usize,
) -> anyhow::Result<usize>
where
    S: VirtualUdpSocket + 'static,
{
    tracing::debug!("sending hard symmetric hole punching packet");
    // Port order comes from the ported P2WLAN sweep (`SweepIterator`, resumable
    // cursor); the wall-clock bound comes from the sweep deadline. The iterator
    // is refilled per step so the caller's `max_packets` budget is honored
    // exactly, and the 1ms intra-scan pacing is preserved (coverage unchanged).
    let mut sent_packets = 0;
    let mut cur_port_idx = port_start_idx;
    let start_ms = monotonic_now_ms();
    while sent_packets < max_packets {
        if super::hard_hard::sweep_expired(start_ms, monotonic_now_ms()) {
            break;
        }
        let mut sweep = super::hard_hard::SweepIterator::new(ports, 1, cur_port_idx);
        let Some(packet) = sweep.next() else {
            break;
        };
        let port = packet.port;
        for pub_ip in public_ips {
            let addr = SocketAddr::V4(SocketAddrV4::new(*pub_ip, port));
            for _ in 0..3 {
                let packet = new_hole_punch_packet(transaction_id, HOLE_PUNCH_PACKET_BODY_LEN);
                udp.send_to(&packet.into_bytes(), addr).await?;
            }
            sent_packets += 1;
        }
        cur_port_idx = sweep.cursor();
        crate::foundation::time::sleep(Duration::from_millis(1)).await;
    }
    Ok(cur_port_idx % ports.len())
}

/// Monotonic milliseconds since process start, used to bound a sweep with
/// [`super::hard_hard::sweep_expired`]. The absolute value is irrelevant.
fn monotonic_now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub struct UdpBothEasySymPunchServer<R, T>
where
    R: UdpHolePunchRuntime,
    T: UdpHolePunchTransportSink + 'static,
{
    common: Arc<UdpHolePunchServerCommon<R, T>>,
    task: Mutex<Option<AbortOnDropHandle<()>>>,
}

impl<R, T> UdpBothEasySymPunchServer<R, T>
where
    R: UdpHolePunchRuntime,
    T: UdpHolePunchTransportSink + 'static,
{
    pub fn new(common: Arc<UdpHolePunchServerCommon<R, T>>) -> Self {
        Self {
            common,
            task: Mutex::new(None),
        }
    }

    pub async fn stop(&self) {
        let mut task = self.task.lock().await;
        if let Some(task) = task.as_mut() {
            task.abort();
            let _ = task.await;
        }
        task.take();
    }

    #[tracing::instrument(skip(self), ret, err)]
    pub async fn send_punch_packet_both_easy_sym(
        &self,
        request: SendPunchPacketBothEasySym,
    ) -> anyhow::Result<SendPunchPacketBothEasySymResponse> {
        tracing::info!("send_punch_packet_both_easy_sym start");
        let busy_resp = Ok(SendPunchPacketBothEasySymResponse {
            is_busy: true,
            base_mapped_addr: None,
        });
        let Ok(mut locked_task) = self.task.try_lock() else {
            return busy_resp;
        };
        if locked_task.is_some() && !locked_task.as_ref().unwrap().is_finished() {
            return busy_resp;
        }

        let cur_mapped_addr = self
            .common
            .stun
            .get_udp_port_mapping(0)
            .await
            .with_context(|| "failed to get udp port mapping")?;

        tracing::info!("send_punch_packet_hard_sym start");
        let socket_count = request.udp_socket_count as usize;
        let transaction_id = request.transaction_id;

        let udp_array = UdpSocketArray::new_with_context(
            socket_count,
            self.common.runtime.clone(),
            self.common.runtime.socket_context(),
        );
        udp_array.start().await?;
        udp_array.add_intreast_tid(transaction_id);

        let punch_packet =
            new_hole_punch_packet(transaction_id, HOLE_PUNCH_PACKET_BODY_LEN).into_bytes();
        let common = self.common.clone();

        let task = tokio::spawn(async move {
            let mut listeners = Vec::new();
            let mut punched = Vec::new();
            let start_time = Instant::now();
            let wait_time_ms = request.wait_time_ms.min(8000);
            while start_time.elapsed() < Duration::from_millis(wait_time_ms as u64) {
                if let Err(e) = udp_array
                    .send_with_all(
                        &punch_packet,
                        SocketAddr::V4(SocketAddrV4::new(
                            request.public_ip,
                            request.dst_port_num as u16,
                        )),
                    )
                    .await
                {
                    tracing::error!(?e, "failed to send hole punch packet");
                    break;
                }

                crate::foundation::time::sleep(Duration::from_millis(100)).await;

                if let Some(s) = udp_array.try_fetch_punched_socket(transaction_id) {
                    tracing::info!(?s, ?transaction_id, "got punched socket in both easy sym");
                    let Some(port) = s.socket.local_addr().ok().map(|addr| addr.port()) else {
                        tracing::warn!("failed to get local addr from punched socket");
                        continue;
                    };
                    let remote_addr = s.remote_addr;
                    drop(s);

                    let listener = match common.runtime.create_port_bound_listener(port).await {
                        Ok(listener) => listener,
                        Err(e) => {
                            tracing::warn!(?e, "failed to create listener");
                            continue;
                        }
                    };
                    let socket = listener.socket.clone();
                    let record = common.track_pending_listener(listener).await;
                    punched.push((socket, remote_addr));
                    listeners.push(record);
                }

                for listener in &listeners {
                    if listener.conn_count() > 0 {
                        tracing::info!(?listener.mapped_addr, "got punched listener");
                        break;
                    }
                }

                if !punched.is_empty() {
                    tracing::debug!(
                        punched_count = punched.len(),
                        "got punched socket and keep sending punch packet"
                    );
                }

                for p in &punched {
                    let (socket, remote_addr) = p;
                    let send_remote_ret = socket.send_to(&punch_packet, *remote_addr).await;
                    tracing::debug!(
                        ?send_remote_ret,
                        ?remote_addr,
                        "send hole punch packet to punched remote"
                    );
                }
            }

            for listener in listeners {
                if listener.conn_count() > 0 {
                    common.promote_pending_listener(listener).await;
                } else {
                    common.retire_pending_listener(listener).await;
                }
            }
            drain_retiring_listeners(common.retiring.as_ref()).await;
        });

        *locked_task = Some(AbortOnDropHandle::new(task));
        Ok(SendPunchPacketBothEasySymResponse {
            is_busy: false,
            base_mapped_addr: Some(cur_mapped_addr),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        io,
        sync::{
            Mutex as StdMutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use async_trait::async_trait;

    use super::*;
    use crate::{
        connectivity::hole_punch::udp::{UdpPunchAcceptor, UdpPunchSocket, UdpResolvedPublicAddr},
        proto::common::StunInfo,
        socket::udp::{UdpBindOptions, UdpSession, UdpSessionKind},
    };

    struct MockSocket {
        local_addr: SocketAddr,
        sent: tokio::sync::Mutex<Vec<(Vec<u8>, SocketAddr)>>,
        fail_next_send: AtomicUsize,
        incoming: StdMutex<VecDeque<(Vec<u8>, SocketAddr)>>,
        incoming_notify: tokio::sync::Notify,
    }

    #[async_trait]
    impl VirtualUdpSocket for MockSocket {
        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok(self.local_addr)
        }

        async fn send_to(&self, data: &[u8], _addr: SocketAddr) -> io::Result<usize> {
            if self.fail_next_send.load(Ordering::Relaxed) != 0 {
                self.fail_next_send.fetch_sub(1, Ordering::Relaxed);
                return Err(io::Error::other("mock send failure"));
            }
            self.sent.lock().await.push((data.to_vec(), _addr));
            Ok(data.len())
        }

        async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
            loop {
                if let Some((data, addr)) = self.incoming.lock().unwrap().pop_front() {
                    let len = data.len().min(buf.len());
                    buf[..len].copy_from_slice(&data[..len]);
                    return Ok((len, addr));
                }
                self.incoming_notify.notified().await;
            }
        }
    }

    #[derive(Debug, Default)]
    struct MockCounter {
        count: AtomicCell<u32>,
    }

    impl ListenerConnectionCounter for MockCounter {
        fn get(&self) -> Option<u32> {
            Some(self.count.load())
        }
    }

    struct MockAcceptor {
        sockets: VecDeque<UdpPunchSocket>,
        _layer: Arc<crate::socket::udp::UdpSessionLayer<MockSocket>>,
    }

    #[async_trait]
    impl UdpPunchAcceptor for MockAcceptor {
        async fn accept(&mut self) -> anyhow::Result<UdpPunchSocket> {
            let Some(socket) = self.sockets.pop_front() else {
                return std::future::pending().await;
            };
            Ok(socket)
        }
    }

    struct MockRuntime {
        listeners: StdMutex<VecDeque<UdpPunchListener<MockSocket>>>,
    }

    impl MockRuntime {
        fn new(listeners: Vec<UdpPunchListener<MockSocket>>) -> Self {
            Self {
                listeners: StdMutex::new(listeners.into()),
            }
        }
    }

    #[async_trait]
    impl UdpHolePunchRuntime for MockRuntime {
        type Socket = MockSocket;

        async fn bind_udp(&self, _options: UdpBindOptions) -> anyhow::Result<Arc<Self::Socket>> {
            Ok(Arc::new(MockSocket {
                local_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
                sent: tokio::sync::Mutex::new(Vec::new()),
                fail_next_send: AtomicUsize::new(0),
                incoming: StdMutex::new(VecDeque::new()),
                incoming_notify: tokio::sync::Notify::new(),
            }))
        }

        async fn resolve_udp_public_addr(
            &self,
            socket: Arc<Self::Socket>,
        ) -> anyhow::Result<UdpResolvedPublicAddr> {
            Ok(UdpResolvedPublicAddr {
                mapped_addr: socket.local_addr()?,
                port_mapping_lease: None,
            })
        }

        async fn create_listener(
            &self,
            _prefer_port_mapping: bool,
        ) -> anyhow::Result<UdpPunchListener<Self::Socket>> {
            self.listeners
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("no listener"))
        }

        async fn create_port_bound_listener(
            &self,
            _port: u16,
        ) -> anyhow::Result<UdpPunchListener<Self::Socket>> {
            self.create_listener(false).await
        }

        async fn connect_with_socket(
            &self,
            socket: Arc<Self::Socket>,
            remote: SocketAddr,
        ) -> anyhow::Result<UdpPunchSocket> {
            let session =
                UdpSession::identity_standalone(socket, remote, UdpSessionKind::EasyTierMux)?;
            Ok(UdpPunchSocket::new(session, remote, ()))
        }
    }

    struct MockStunInfoProvider;

    #[async_trait]
    impl StunInfoProvider for MockStunInfoProvider {
        fn get_stun_info(&self) -> StunInfo {
            StunInfo::default()
        }

        async fn get_udp_port_mapping(&self, _port: u16) -> anyhow::Result<SocketAddr> {
            Ok(SocketAddr::from(([203, 0, 113, 1], 10000)))
        }

        async fn get_tcp_port_mapping(&self, _port: u16) -> anyhow::Result<SocketAddr> {
            unreachable!("TCP mapping is not used by UDP hole-punch tests")
        }

        fn update_stun_info(&self) {}
    }

    fn mock_stun() -> Arc<dyn StunInfoProvider> {
        Arc::new(MockStunInfoProvider)
    }

    #[derive(Default)]
    struct MockSink {
        server_tunnels: AtomicUsize,
    }

    #[async_trait]
    impl UdpHolePunchTransportSink for MockSink {
        async fn add_client_transport(
            &self,
            _connected: crate::connectivity::transport::ConnectedUdpSession,
            _requested_url: url::Url,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        async fn add_server_transport(
            &self,
            _connected: crate::connectivity::transport::ConnectedUdpSession,
            _requested_url: url::Url,
        ) -> anyhow::Result<()> {
            self.server_tunnels.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    fn listener(port: u16, sockets: Vec<UdpPunchSocket>) -> UdpPunchListener<MockSocket> {
        let socket = Arc::new(MockSocket {
            local_addr: SocketAddr::from(([127, 0, 0, 1], port)),
            sent: tokio::sync::Mutex::new(Vec::new()),
            fail_next_send: AtomicUsize::new(0),
            incoming: StdMutex::new(VecDeque::new()),
            incoming_notify: tokio::sync::Notify::new(),
        });
        let layer = Arc::new(crate::socket::udp::UdpSessionLayer::new(socket.clone()));
        UdpPunchListener {
            socket,
            hole_punch_observers: layer.hole_punch_observers(),
            mapped_addr: SocketAddr::from(([203, 0, 113, 1], port)),
            conn_counter: Arc::new(MockCounter::default()),
            acceptor: Box::new(MockAcceptor {
                sockets: sockets.into(),
                _layer: layer,
            }),
            connector: Arc::new(MockConnectorLayer),
            port_mapping_lease: None,
        }
    }

    struct MockConnectorLayer;

    #[async_trait]
    impl UdpPunchConnectorLayer for MockConnectorLayer {
        async fn connect(&self, _remote: SocketAddr) -> anyhow::Result<UdpPunchSocket> {
            anyhow::bail!("mock connector layer has no session")
        }
    }

    #[tokio::test]
    async fn server_keeps_both_easy_sym_listener_pool_separate() {
        let runtime = Arc::new(MockRuntime::new(Vec::new()));
        let sink = Arc::new(MockSink::default());
        let server =
            UdpHolePunchServer::new(runtime, mock_stun(), sink, UdpSymPunchLock::default());

        assert!(!Arc::ptr_eq(
            &server.common,
            &server.both_easy_sym_server.common
        ));
    }

    #[test]
    fn server_constructor_is_cold() {
        let runtime = Arc::new(MockRuntime::new(Vec::new()));
        let sink = Arc::new(MockSink::default());

        let _server =
            UdpHolePunchServer::new(runtime, mock_stun(), sink, UdpSymPunchLock::default());
    }

    #[tokio::test]
    async fn common_lifecycle_joins_cleanup_and_listener_tasks() {
        let runtime = Arc::new(MockRuntime::new(vec![listener(10003, Vec::new())]));
        let sink = Arc::new(MockSink::default());
        let common = Arc::new(UdpHolePunchServerCommon::new(runtime, mock_stun(), sink));

        common.start().await;
        common.select_listener(false, false).await.unwrap();
        common.stop().await;

        assert!(common.cleanup_task.lock().await.is_none());
        assert!(common.listeners.lock().await.is_empty());
    }

    #[tokio::test]
    async fn select_listener_creates_and_finds_listener() {
        let runtime = Arc::new(MockRuntime::new(vec![listener(10000, Vec::new())]));
        let sink = Arc::new(MockSink::default());
        let common = UdpHolePunchServerCommon::new(runtime, mock_stun(), sink);

        let selected = common.select_listener(false, true).await.unwrap();

        assert_eq!(
            selected.mapped_addr,
            SocketAddr::from(([203, 0, 113, 1], 10000))
        );
        assert_eq!(
            selected.socket.local_addr().unwrap(),
            SocketAddr::from(([127, 0, 0, 1], 10000))
        );
        assert!(common.find_listener(&selected.mapped_addr).await.is_some());
    }

    #[tokio::test]
    async fn accepted_tunnel_is_forwarded_to_sink() {
        let socket = Arc::new(MockSocket {
            local_addr: SocketAddr::from(([127, 0, 0, 1], 10001)),
            sent: tokio::sync::Mutex::new(Vec::new()),
            fail_next_send: AtomicUsize::new(0),
            incoming: StdMutex::new(VecDeque::new()),
            incoming_notify: tokio::sync::Notify::new(),
        });
        let remote_addr = SocketAddr::from(([127, 0, 0, 1], 20001));
        let session =
            UdpSession::identity_standalone(socket, remote_addr, UdpSessionKind::EasyTierMux)
                .unwrap();
        let punched_socket = UdpPunchSocket::new(session, remote_addr, ());
        let runtime = Arc::new(MockRuntime::new(vec![listener(
            10001,
            vec![punched_socket],
        )]));
        let sink = Arc::new(MockSink::default());
        let common = UdpHolePunchServerCommon::new(runtime, mock_stun(), sink.clone());

        common.select_listener(false, false).await.unwrap();

        for _ in 0..10 {
            if sink.server_tunnels.load(Ordering::Relaxed) == 1 {
                return;
            }
            tokio::task::yield_now().await;
        }

        assert_eq!(sink.server_tunnels.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn selected_listener_observes_first_packet_before_cone_rpc_arrives() {
        let runtime = Arc::new(MockRuntime::new(vec![listener(10002, Vec::new())]));
        let server = UdpHolePunchServer::new(
            runtime,
            mock_stun(),
            Arc::new(MockSink::default()),
            UdpSymPunchLock::default(),
        );
        server.start().await;
        let selected = server
            .select_punch_listener(SelectPunchListener {
                force_new: false,
                prefer_port_mapping: false,
                transaction_id: Some(0),
                requester_mapped_addr: None,
            })
            .await
            .unwrap();
        assert_eq!(selected.transaction_id, Some(0));
        let socket = server
            .common
            .find_listener(&selected.listener_mapped_addr)
            .await
            .unwrap();
        let source = SocketAddr::from(([198, 51, 100, 1], 33140));
        socket.incoming.lock().unwrap().push_back((
            new_hole_punch_packet(0, HOLE_PUNCH_PACKET_BODY_LEN)
                .into_bytes()
                .to_vec(),
            source,
        ));
        socket.incoming_notify.notify_one();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !socket.incoming.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let dest_addr = SocketAddr::from(([198, 51, 100, 1], 33105));
        server
            .send_punch_packet_cone(SendPunchPacketCone {
                listener_mapped_addr: selected.listener_mapped_addr,
                dest_addr,
                transaction_id: 0,
                packet_count_per_batch: 2,
                packet_batch_count: 1,
                packet_interval_ms: 0,
            })
            .await
            .unwrap();
        let sent = socket.sent.lock().await;
        assert_eq!(sent.len(), 4);
        assert_eq!(
            sent.iter().filter(|(_, addr)| *addr == dest_addr).count(),
            2
        );
        assert_eq!(sent.iter().filter(|(_, addr)| *addr == source).count(), 2);
        drop(sent);
        server.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn cleanup_expires_abandoned_listener_registration() {
        let runtime = Arc::new(MockRuntime::new(vec![listener(10002, Vec::new())]));
        let server = UdpHolePunchServer::new(
            runtime,
            mock_stun(),
            Arc::new(MockSink::default()),
            UdpSymPunchLock::default(),
        );
        server.start().await;
        let selected = server
            .select_punch_listener(SelectPunchListener {
                force_new: false,
                prefer_port_mapping: false,
                transaction_id: Some(9),
                requester_mapped_addr: None,
            })
            .await
            .unwrap();
        assert!(
            server
                .common
                .prepare_hole_punch(&selected.listener_mapped_addr, 9)
                .await
                .is_err()
        );
        // Let the existing periodic cleanup run as the paused clock advances.
        crate::foundation::time::sleep(PREPARED_CONE_PUNCH_TIMEOUT + Duration::from_secs(5)).await;
        server
            .common
            .prepare_hole_punch(&selected.listener_mapped_addr, 9)
            .await
            .unwrap();
        server.stop().await;
    }

    #[tokio::test]
    async fn cone_sender_adds_observed_source_during_last_batch_and_deduplicates() {
        let runtime = Arc::new(MockRuntime::new(vec![listener(10002, Vec::new())]));
        let server = UdpHolePunchServer::new(
            runtime,
            mock_stun(),
            Arc::new(MockSink::default()),
            UdpSymPunchLock::default(),
        );
        server.start().await;
        let selected = server
            .select_punch_listener(SelectPunchListener {
                force_new: false,
                prefer_port_mapping: false,
                transaction_id: None,
                requester_mapped_addr: None,
            })
            .await
            .unwrap();
        let socket = server
            .common
            .find_listener(&selected.listener_mapped_addr)
            .await
            .unwrap();
        let request = SendPunchPacketCone {
            listener_mapped_addr: selected.listener_mapped_addr,
            dest_addr: SocketAddr::from(([198, 51, 100, 1], 33105)),
            transaction_id: 9,
            packet_count_per_batch: 2,
            packet_batch_count: 1,
            packet_interval_ms: 100,
        };
        for observed_addr in [
            SocketAddr::from(([198, 51, 100, 1], 33140)),
            request.dest_addr,
        ] {
            socket.sent.lock().await.clear();
            let send = server.send_punch_packet_cone(request.clone());
            let observe = async {
                loop {
                    if socket.sent.lock().await.len() == 2 {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                socket.incoming.lock().unwrap().push_back((
                    new_hole_punch_packet(request.transaction_id, HOLE_PUNCH_PACKET_BODY_LEN)
                        .into_bytes()
                        .to_vec(),
                    observed_addr,
                ));
                socket.incoming_notify.notify_one();
            };
            let (result, _) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(send, observe)
            })
            .await
            .unwrap();
            result.unwrap();
            let sent = socket.sent.lock().await;
            let expected_count = if observed_addr == request.dest_addr {
                2
            } else {
                4
            };
            assert_eq!(sent.len(), expected_count);
            assert_eq!(
                sent.iter()
                    .filter(|(_, addr)| *addr == request.dest_addr)
                    .count(),
                2
            );
            for (packet, _) in sent.iter() {
                assert_eq!(
                    crate::packet::hole_punch_packet_tid(packet, HOLE_PUNCH_PACKET_BODY_LEN),
                    Some(request.transaction_id)
                );
            }
            if observed_addr != request.dest_addr {
                assert_eq!(
                    sent.iter()
                        .filter(|(_, addr)| *addr == observed_addr)
                        .count(),
                    2
                );
            }
        }
        let (_, observer) = server
            .common
            .observe_hole_punch(&request.listener_mapped_addr, request.transaction_id)
            .await
            .unwrap();
        assert_eq!(observer.source_addr(), None);
        drop(observer);
        server.stop().await;
    }

    #[tokio::test]
    async fn cancelling_cone_sender_unregisters_observed_source() {
        let socket = Arc::new(MockSocket {
            local_addr: SocketAddr::from(([127, 0, 0, 1], 10002)),
            sent: tokio::sync::Mutex::new(Vec::new()),
            fail_next_send: AtomicUsize::new(0),
            incoming: StdMutex::new(VecDeque::new()),
            incoming_notify: tokio::sync::Notify::new(),
        });
        let layer = crate::socket::udp::UdpSessionLayer::new(socket.clone());
        let request = SendPunchPacketCone {
            listener_mapped_addr: SocketAddr::from(([203, 0, 113, 1], 10002)),
            dest_addr: SocketAddr::from(([198, 51, 100, 1], 33105)),
            transaction_id: 9,
            packet_count_per_batch: 2,
            packet_batch_count: 5,
            packet_interval_ms: 400,
        };
        let observer = layer
            .hole_punch_observers()
            .observe(request.transaction_id)
            .unwrap();
        let send_socket = socket.clone();
        let task = tokio::spawn(async move {
            send_cone_hole_punch_packets(send_socket, &request, observer).await
        });
        while socket.sent.lock().await.is_empty() {
            tokio::task::yield_now().await;
        }
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(
            layer
                .hole_punch_observers()
                .observe(9)
                .unwrap()
                .source_addr(),
            None
        );
    }

    #[tokio::test]
    async fn cone_packet_sender_keeps_old_batch_shape() {
        let socket = Arc::new(MockSocket {
            local_addr: SocketAddr::from(([127, 0, 0, 1], 10002)),
            sent: tokio::sync::Mutex::new(Vec::new()),
            fail_next_send: AtomicUsize::new(0),
            incoming: StdMutex::new(VecDeque::new()),
            incoming_notify: tokio::sync::Notify::new(),
        });
        let request = SendPunchPacketCone {
            listener_mapped_addr: SocketAddr::from(([203, 0, 113, 1], 10002)),
            dest_addr: SocketAddr::from(([198, 51, 100, 1], 20000)),
            transaction_id: 9,
            packet_count_per_batch: 2,
            packet_batch_count: 3,
            packet_interval_ms: 0,
        };

        let layer = crate::socket::udp::UdpSessionLayer::new(socket.clone());
        let observer = layer
            .hole_punch_observers()
            .observe(request.transaction_id)
            .unwrap();
        send_cone_hole_punch_packets(socket.clone(), &request, observer)
            .await
            .unwrap();

        let sent = socket.sent.lock().await;
        assert_eq!(sent.len(), 6);
        assert!(sent.iter().all(|(_, addr)| *addr == request.dest_addr));
    }

    #[tokio::test]
    async fn cone_packet_sender_rejects_malformed_dest_ip() {
        let socket = Arc::new(MockSocket {
            local_addr: SocketAddr::from(([127, 0, 0, 1], 10004)),
            sent: tokio::sync::Mutex::new(Vec::new()),
            fail_next_send: AtomicUsize::new(0),
            incoming: StdMutex::new(VecDeque::new()),
            incoming_notify: tokio::sync::Notify::new(),
        });
        let request = SendPunchPacketCone {
            listener_mapped_addr: SocketAddr::from(([203, 0, 113, 1], 10004)),
            dest_addr: SocketAddr::from(([0, 0, 0, 0], 20000)),
            transaction_id: 9,
            packet_count_per_batch: 2,
            packet_batch_count: 3,
            packet_interval_ms: 0,
        };

        let layer = crate::socket::udp::UdpSessionLayer::new(socket.clone());
        let observer = layer
            .hole_punch_observers()
            .observe(request.transaction_id)
            .unwrap();
        let err = send_cone_hole_punch_packets(socket.clone(), &request, observer)
            .await
            .unwrap_err();

        assert!(err.to_string().contains("dest_ip is malformed"));
        assert!(socket.sent.lock().await.is_empty());
    }

    #[tokio::test]
    async fn cone_packet_sender_continues_after_send_error() {
        let socket = Arc::new(MockSocket {
            local_addr: SocketAddr::from(([127, 0, 0, 1], 10005)),
            sent: tokio::sync::Mutex::new(Vec::new()),
            fail_next_send: AtomicUsize::new(1),
            incoming: StdMutex::new(VecDeque::new()),
            incoming_notify: tokio::sync::Notify::new(),
        });
        let request = SendPunchPacketCone {
            listener_mapped_addr: SocketAddr::from(([203, 0, 113, 1], 10005)),
            dest_addr: SocketAddr::from(([198, 51, 100, 1], 20000)),
            transaction_id: 9,
            packet_count_per_batch: 2,
            packet_batch_count: 1,
            packet_interval_ms: 0,
        };

        let layer = crate::socket::udp::UdpSessionLayer::new(socket.clone());
        let observer = layer
            .hole_punch_observers()
            .observe(request.transaction_id)
            .unwrap();
        send_cone_hole_punch_packets(socket.clone(), &request, observer)
            .await
            .unwrap();

        let sent = socket.sent.lock().await;
        assert_eq!(sent.len(), 1);
    }

    #[tokio::test]
    async fn predictable_sender_uses_valid_boundary_ports() {
        for (base_port_num, max_port_num, is_incremental, expected_ports) in [
            (10000, 4, true, vec![10001, 10002, 10003, 10004]),
            (10000, 4, false, vec![9996, 9997, 9998, 9999]),
            (65534, 50, true, vec![65535]),
            (2, 50, false, vec![1]),
            (65535, 50, true, vec![]),
            (1, 50, false, vec![]),
        ] {
            let public_ips = vec![Ipv4Addr::new(198, 51, 100, 1)];
            let listener = listener(10007, Vec::new());
            let socket = listener.socket.clone();
            let listener_mapped_addr = listener.mapped_addr;
            let server = UdpHolePunchServer::new(
                Arc::new(MockRuntime::new(vec![listener])),
                mock_stun(),
                Arc::new(MockSink::default()),
                UdpSymPunchLock::default(),
            );
            server.common.select_listener(false, false).await.unwrap();
            let result = server
                .send_punch_packet_easy_sym_inner(SendPunchPacketEasySym {
                    listener_mapped_addr,
                    public_ips: public_ips.clone(),
                    transaction_id: 9,
                    base_port_num,
                    max_port_num,
                    is_incremental,
                    predicted_ports: Vec::new(),
                    advertised_step: None,
                })
                .await;
            assert_eq!(result.is_ok(), !expected_ports.is_empty());
            let sent = socket.sent.lock().await;
            assert_eq!(sent.len(), expected_ports.len() * public_ips.len() * 3 * 2);
            for ip in &public_ips {
                for port in &expected_ports {
                    assert_eq!(
                        sent.iter()
                            .filter(|(_, addr)| *addr == SocketAddr::from((*ip, *port)))
                            .count(),
                        6
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn predictable_sender_prefers_model_predicted_ports() {
        let public_ips = vec![Ipv4Addr::new(198, 51, 100, 1)];
        let listener = listener(10008, Vec::new());
        let socket = listener.socket.clone();
        let listener_mapped_addr = listener.mapped_addr;
        let server = UdpHolePunchServer::new(
            Arc::new(MockRuntime::new(vec![listener])),
            mock_stun(),
            Arc::new(MockSink::default()),
            UdpSymPunchLock::default(),
        );
        server.common.select_listener(false, false).await.unwrap();

        // The predicted list is non-contiguous and not the base +/- window, so
        // the sent set proves the server scanned exactly these ports.
        let predicted = vec![40010u16, 40014, 40018];
        server
            .send_punch_packet_easy_sym_inner(SendPunchPacketEasySym {
                listener_mapped_addr,
                public_ips: public_ips.clone(),
                transaction_id: 11,
                base_port_num: 40000,
                max_port_num: 1,
                is_incremental: true,
                predicted_ports: predicted.clone(),
                advertised_step: None,
            })
            .await
            .unwrap();

        let sent = socket.sent.lock().await;
        assert_eq!(sent.len(), predicted.len() * public_ips.len() * 3 * 2);
        for port in &predicted {
            assert_eq!(
                sent.iter()
                    .filter(|(_, addr)| *addr == SocketAddr::from((public_ips[0], *port)))
                    .count(),
                6
            );
        }
    }

    #[tokio::test]
    async fn predictable_sender_keeps_packet_budget_with_multiple_public_ips() {
        let listener = listener(10007, Vec::new());
        let socket = listener.socket.clone();
        let listener_mapped_addr = listener.mapped_addr;
        let server = UdpHolePunchServer::new(
            Arc::new(MockRuntime::new(vec![listener])),
            mock_stun(),
            Arc::new(MockSink::default()),
            UdpSymPunchLock::default(),
        );
        server.common.select_listener(false, false).await.unwrap();
        let public_ips = vec![
            Ipv4Addr::new(198, 51, 100, 1),
            Ipv4Addr::new(198, 51, 100, 2),
        ];
        server
            .send_punch_packet_easy_sym_inner(SendPunchPacketEasySym {
                listener_mapped_addr,
                public_ips: public_ips.clone(),
                transaction_id: 9,
                base_port_num: 10000,
                max_port_num: 50,
                is_incremental: true,
                predicted_ports: Vec::new(),
                advertised_step: None,
            })
            .await
            .unwrap();

        let sent = socket.sent.lock().await;
        assert_eq!(sent.len(), 300);
        for ip in public_ips {
            assert!(sent.iter().any(|(_, addr)| addr.ip() == ip));
        }
    }

    #[tokio::test]
    async fn symmetric_packet_sender_returns_next_port_index() {
        let socket = Arc::new(MockSocket {
            local_addr: SocketAddr::from(([127, 0, 0, 1], 10003)),
            sent: tokio::sync::Mutex::new(Vec::new()),
            fail_next_send: AtomicUsize::new(0),
            incoming: StdMutex::new(VecDeque::new()),
            incoming_notify: tokio::sync::Notify::new(),
        });
        let next_idx = send_symmetric_hole_punch_packet(
            &[10, 11, 12],
            socket.clone(),
            9,
            &[Ipv4Addr::new(198, 51, 100, 1)],
            1,
            2,
        )
        .await
        .unwrap();

        assert_eq!(next_idx, 0);
        let sent = socket.sent.lock().await;
        assert_eq!(sent.len(), 6);
        assert_eq!(sent[0].1, SocketAddr::from(([198, 51, 100, 1], 11)));
        assert_eq!(sent[3].1, SocketAddr::from(([198, 51, 100, 1], 12)));
    }

    #[tokio::test]
    async fn symmetric_packet_sender_returns_send_error() {
        let socket = Arc::new(MockSocket {
            local_addr: SocketAddr::from(([127, 0, 0, 1], 10006)),
            sent: tokio::sync::Mutex::new(Vec::new()),
            fail_next_send: AtomicUsize::new(1),
            incoming: StdMutex::new(VecDeque::new()),
            incoming_notify: tokio::sync::Notify::new(),
        });

        let err = send_symmetric_hole_punch_packet(
            &[10],
            socket.clone(),
            9,
            &[Ipv4Addr::new(198, 51, 100, 1)],
            0,
            1,
        )
        .await
        .unwrap_err();

        assert!(err.to_string().contains("mock send failure"));
        assert!(socket.sent.lock().await.is_empty());
    }

    #[tokio::test]
    async fn both_easy_sym_server_reports_busy_while_task_running() {
        let runtime = Arc::new(MockRuntime::new(Vec::new()));
        let sink = Arc::new(MockSink::default());
        let common = Arc::new(UdpHolePunchServerCommon::new(runtime, mock_stun(), sink));
        let server = UdpBothEasySymPunchServer::new(common);
        let request = SendPunchPacketBothEasySym {
            udp_socket_count: 1,
            public_ip: Ipv4Addr::new(198, 51, 100, 1),
            transaction_id: 9,
            dst_port_num: 20000,
            wait_time_ms: 500,
        };

        let first_response = server
            .send_punch_packet_both_easy_sym(request.clone())
            .await
            .unwrap();
        assert!(!first_response.is_busy);
        assert_eq!(
            first_response.base_mapped_addr,
            Some(SocketAddr::from(([203, 0, 113, 1], 10000)))
        );

        let busy_response = server
            .send_punch_packet_both_easy_sym(request)
            .await
            .unwrap();
        assert!(busy_response.is_busy);
        assert!(busy_response.base_mapped_addr.is_none());
    }
}
