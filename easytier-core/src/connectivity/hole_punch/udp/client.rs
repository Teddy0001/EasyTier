use std::{
    collections::VecDeque,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use guarden::defer;
use quanta::Instant;
use rand::Rng;
use tokio::sync::RwLock;
use tokio_util::task::AbortOnDropHandle;

use crate::{
    config::PeerId,
    connectivity::stun::StunInfoProvider,
    packet::{HOLE_PUNCH_PACKET_BODY_LEN, new_hole_punch_packet},
    socket::udp::{UdpBindOptions, VirtualUdpSocket},
};

use super::predict::DirectionPattern;
use super::{
    LearnedPortPredictor, ModeledPortPredictor, PunchTuning, SelectPunchListener,
    SendPunchPacketBothEasySym, SendPunchPacketCone, SendPunchPacketEasySym,
    SendPunchPacketHardSym, UdpHolePunchRuntime, UdpHolePunchSignalError, UdpHolePunchSignaling,
    UdpNatType, UdpPunchSocket, UdpSocketArray,
};

#[derive(Debug, thiserror::Error)]
pub enum UdpHolePunchClientError {
    #[error("signaling: {0}")]
    Signaling(#[from] UdpHolePunchSignalError),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub type UdpHolePunchClientResult<T> = Result<T, UdpHolePunchClientError>;

/// Human-readable direction label for logs.
fn predictor_direction_label(reverse: bool) -> &'static str {
    if reverse {
        super::predict::DirectionPattern::Reverse.as_str()
    } else {
        super::predict::DirectionPattern::Forward.as_str()
    }
}

const REMOTE_WAIT_TIME_MS: u64 = 5000;

/// Legacy single-point offset (kept for the easy-sym→cone request base and
/// tests). The scan window itself now comes from `PunchTuning`.
const DST_PORT_OFFSET: u16 = 20;

pub fn apply_peer_easy_sym_port_offset(base_port: u16, peer_is_incremental: bool) -> u16 {
    if peer_is_incremental {
        base_port.saturating_add(DST_PORT_OFFSET)
    } else {
        base_port.saturating_sub(DST_PORT_OFFSET).max(1)
    }
}

#[tracing::instrument(skip(runtime, signaling), fields(dst_peer_id), err)]
pub async fn punch_cone_to_cone<R, S>(
    runtime: Arc<R>,
    signaling: Arc<S>,
    dst_peer_id: PeerId,
) -> UdpHolePunchClientResult<Option<UdpPunchSocket>>
where
    R: UdpHolePunchRuntime,
    S: UdpHolePunchSignaling + 'static,
{
    tracing::info!(?dst_peer_id, "start hole punching");
    let tid = rand::random();

    let resp = signaling
        .select_punch_listener(
            dst_peer_id,
            SelectPunchListener {
                force_new: false,
                prefer_port_mapping: true,
                transaction_id: Some(tid),
                // This helper has no STUN provider, so it cannot advertise its
                // own mapping; the peer's listener stays unwarmed here.
                requester_mapped_addr: None,
            },
        )
        .await?;
    if resp
        .transaction_id
        .is_some_and(|registered| registered != tid)
    {
        return Err(UdpHolePunchSignalError::RemoteRejected(
            "listener registered a different hole-punch transaction".into(),
        )
        .into());
    }
    tracing::debug!(
        source_observation_registered = resp.transaction_id == Some(tid),
        "selected hole-punch listener"
    );
    let remote_mapped_addr = resp.listener_mapped_addr;

    let local_socket = UdpHolePunchRuntime::bind_udp(
        runtime.as_ref(),
        UdpBindOptions::hole_punch_control().with_context(
            runtime
                .socket_context()
                .with_ip_version(crate::socket::IpVersion::V4),
        ),
    )
    .await?;
    let resolved = runtime
        .resolve_udp_public_addr(local_socket.clone())
        .await?;
    let local_mapped_addr = resolved.mapped_addr;
    let _local_port_mapping_lease = resolved.port_mapping_lease;

    tracing::debug!(
        ?local_mapped_addr,
        ?remote_mapped_addr,
        "hole punch got remote listener"
    );

    let punch_packet = new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN).into_bytes();

    send_from_local(local_socket.as_ref(), &punch_packet, remote_mapped_addr).await?;

    let signaling_for_task = signaling.clone();
    let _punch_task = AbortOnDropHandle::new(tokio::spawn(async move {
        if let Err(e) = signaling_for_task
            .send_punch_packet_cone(
                dst_peer_id,
                SendPunchPacketCone {
                    listener_mapped_addr: remote_mapped_addr,
                    dest_addr: local_mapped_addr,
                    transaction_id: tid,
                    packet_count_per_batch: 2,
                    packet_batch_count: 5,
                    packet_interval_ms: 400,
                },
            )
            .await
        {
            tracing::error!(?e, "failed to call remote send punch packet");
        }
    }));

    // The session layer owns receive while connecting. A reachable listener can
    // reply to SYN's actual source even when the STUN candidate differs.
    for _ in 0..2 {
        let connect = runtime.connect_with_socket(local_socket.clone(), remote_mapped_addr);
        tokio::pin!(connect);
        loop {
            tokio::select! {
                result = &mut connect => {
                    match result {
                        Ok(socket) => {
                            tracing::info!(?socket, "hole punched");
                            return Ok(Some(socket));
                        }
                        Err(e) => {
                            tracing::error!(?e, "failed to connect with socket");
                            break;
                        }
                    }
                }
                _ = crate::foundation::time::sleep(std::time::Duration::from_millis(200)) => {
                    send_from_local(local_socket.as_ref(), &punch_packet, remote_mapped_addr).await?;
                }
            }
        }
    }

    Ok(None)
}

async fn send_from_local<S>(
    socket: &S,
    punch_packet: &[u8],
    remote_mapped_addr: SocketAddr,
) -> UdpHolePunchClientResult<()>
where
    S: VirtualUdpSocket,
{
    for _ in 0..3 {
        socket
            .send_to(punch_packet, remote_mapped_addr)
            .await
            .map_err(anyhow::Error::from)?;
    }
    Ok(())
}

pub struct UdpSymToConePunchClient<R, S>
where
    R: UdpHolePunchRuntime,
    S: UdpHolePunchSignaling + 'static,
{
    runtime: Arc<R>,
    signaling: Arc<S>,
    stun: Arc<dyn StunInfoProvider>,
    udp_array: RwLock<Option<Arc<UdpSocketArray<R>>>>,
    try_direct_connect: AtomicBool,
    punch_predictably: AtomicBool,
    /// Rolling history of the peer's advertised fresh base ports (allocation
    /// order), used to train the P2WLAN port model across rounds.
    base_port_history: StdMutex<VecDeque<u16>>,
    /// Next index to push into `base_port_history`.
    base_port_cursor: AtomicUsize,
    /// Cross-round adaptive predictor for the peer's allocation stride and
    /// direction (ported P2WLAN `LearnedPortPredictor`). The client is
    /// long-lived, so learning persists between punch rounds.
    predictor: StdMutex<LearnedPortPredictor>,
    tuning: PunchTuning,
}

impl<R, S> UdpSymToConePunchClient<R, S>
where
    R: UdpHolePunchRuntime,
    S: UdpHolePunchSignaling + 'static,
{
    /// Convenience constructor using the process-wide tuning. The connector
    /// builds via [`with_tuning`]; kept for callers/tests that want the default.
    ///
    /// Non-algorithm: test/convenience constructor (P2WLAN governance/② layer),
    /// not a punch-strategy algorithm.
    #[allow(dead_code)]
    pub fn new(runtime: Arc<R>, signaling: Arc<S>, stun: Arc<dyn StunInfoProvider>) -> Self {
        Self::with_tuning(runtime, signaling, stun, super::tuning::global_tuning())
    }

    pub fn with_tuning(
        runtime: Arc<R>,
        signaling: Arc<S>,
        stun: Arc<dyn StunInfoProvider>,
        tuning: PunchTuning,
    ) -> Self {
        Self {
            runtime,
            signaling,
            stun,
            udp_array: RwLock::new(None),
            try_direct_connect: AtomicBool::new(true),
            punch_predictably: AtomicBool::new(true),
            base_port_history: StdMutex::new(VecDeque::new()),
            base_port_cursor: AtomicUsize::new(0),
            predictor: StdMutex::new(LearnedPortPredictor::new()),
            tuning,
        }
    }

    /// Reset the cross-round port learner (network change / reconnect).
    /// A6: the stride this endpoint has learned for the peer, published so the
    /// peer can seed its own learner. `None` when the learner is not confident.
    pub fn predictor_learned_step(&self) -> Option<i16> {
        self.predictor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .estimate()
    }

    pub fn reset_predictor(&self) {
        self.predictor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reset();
        let mut history = self
            .base_port_history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        history.clear();
    }

    /// Train the learner with an authoritative stride the peer advertised.
    ///
    /// A6: the stride travels on the wire as `advertised_step` in
    /// `SendPunchPacketEasySymRequest`. The consuming side is the *remote*
    /// server, which turns it into stride-spaced scan candidates
    /// (`send_punch_packet_easy_sym_inner`); this local setter is the mirror
    /// image kept for a caller that already holds the peer's stride. Our own
    /// learner derives it from the observed base sequence
    /// (`observe_base` + `estimate`), so this is redundant locally today.
    #[allow(dead_code)]
    pub fn observe_advertised_step(&self, step: i16) {
        self.predictor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .observe_advertised_step(step);
    }

    /// Build the outbound candidate list for the peer's fresh mapping.
    ///
    /// Feeds the peer's advertised base port into the port model; when the
    /// model is trained (>= 3 bases) it returns the ranked prediction, else an
    /// empty list so the server falls back to the base +/- window.
    fn predicted_ports_for_easy_sym(&self, base: u16) -> Vec<u16> {
        let mut history = self
            .base_port_history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        history.push_back(base);
        if history.len() > 32 {
            history.pop_front();
        }
        self.base_port_cursor.store(
            self.base_port_cursor
                .load(Ordering::Relaxed)
                .wrapping_add(1),
            Ordering::Relaxed,
        );
        // Feed the cross-round learner the peer's advertised base, then train
        // its stride/direction. Both drive the ranked prediction below.
        let (step_estimate, reverse_window, learner_confidence, learner_revisions) = {
            let mut predictor = self
                .predictor
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            predictor.observe_base(base);
            let step = predictor.estimate();
            let reverse = matches!(predictor.direction(), DirectionPattern::Reverse);
            let confidence = predictor.confidence();
            let revisions = predictor.revision_count();
            (step, reverse, confidence, revisions)
        };
        tracing::debug!(
            base,
            direction = predictor_direction_label(reverse_window),
            step_estimate = ?step_estimate,
            confidence = learner_confidence,
            revisions = learner_revisions,
            "easy-sym learner state"
        );
        let sequence: Vec<u16> = history.iter().copied().collect();
        // Build the model from a validated batch so a stale/inconsistent
        // observation set never drives a prediction (ported
        // `build_model_for_batch` + `model_is_fresh`). The synthesized batch
        // carries monotonic stamps so freshness always holds for the in-memory
        // history.
        let batch = super::port_model::MappingBatch {
            observations: sequence
                .iter()
                .enumerate()
                .map(|(idx, port)| super::port_model::MappingObservation {
                    sequence: idx as u16,
                    observed_port: *port,
                    observed_ip: std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    sent_at_ms: idx as u64,
                    responded_at_ms: idx as u64 + 1,
                })
                .collect(),
            started_at_ms: 0,
        };
        let now_ms = sequence.len() as u64;
        let model = super::port_model::build_model_for_batch(
            &batch,
            super::FRESH_MAPPING_MODEL_MAX_AGE,
            now_ms,
        )
        .unwrap_or_else(|_| super::port_model::build_model(&sequence, None, 0));
        if model.kind.is_predictable()
            && super::port_model::model_is_fresh(&model, super::FRESH_MAPPING_MODEL_MAX_AGE, now_ms)
        {
            // Admission view: infer the coarse allocation behavior from the
            // observed sequence so the model and the RFC4787 axis never
            // disagree (ported P2WLAN `infer_allocation_model` +
            // `allocation_from_admission`).
            let admission = super::port_model::infer_allocation_model(&batch.observations);
            let allocation_axis = super::nat_caps::allocation_from_admission(&admission);
            tracing::debug!(
                model = model.kind.label(),
                admission = admission.kind.label(),
                predictable = admission.kind.is_predictable(),
                ?allocation_axis,
                "easy-sym allocation admission"
            );
            // Ranking carries the learned stride as a secondary hypothesis and
            // the CGNAT consumption window for the rendezvous wait. When the
            // model is fresh and fixed-step, `predict_for_rendezvous` spends the
            // bounded successor budget for the scheduled window (ported
            // P2WLAN `predict_for_rendezvous`); otherwise fall back to the
            // generic learning-aware ranking.
            let rendezvous = super::hard_hard::predict_for_rendezvous(
                &model,
                base,
                now_ms,
                super::FRESH_MAPPING_MODEL_MAX_AGE,
            );
            let candidates = match rendezvous {
                Ok(predicted) if !predicted.is_empty() => predicted,
                _ => super::port_model::predict_ports_with_learning(
                    &model,
                    base,
                    0,
                    0,
                    step_estimate,
                    reverse_window,
                ),
            };
            super::hard_hard::plan::bounded_prediction_window(
                &candidates.iter().map(|c| c.port).collect::<Vec<_>>(),
                self.tuning.max_predicted_ports,
            )
        } else {
            // Untrained model: fall back to the outward-interleaved base +/-
            // window so a single-point guess still wins immediately (ported
            // `easy_sym_scan_ports`; the default window is the fused constant).
            if self.tuning.easy_sym_scan_window == super::common::EASY_SYM_SCAN_WINDOW {
                super::common::easy_sym_scan_ports(base, !reverse_window)
            } else {
                super::common::easy_sym_scan_ports_with_window(
                    base,
                    !reverse_window,
                    self.tuning.easy_sym_scan_window,
                )
            }
        }
    }

    pub async fn clear_udp_array(&self) {
        let mut wlocked = self.udp_array.write().await;
        wlocked.take();
    }

    pub(crate) async fn prepare_udp_array(&self) -> anyhow::Result<Arc<UdpSocketArray<R>>> {
        let mut wlocked = self.udp_array.write().await;
        let udp_array = wlocked
            .get_or_insert_with(|| {
                Arc::new(UdpSocketArray::new_with_context(
                    self.tuning.hard_sym_socket_count,
                    self.runtime.clone(),
                    self.runtime.socket_context(),
                ))
            })
            .clone();
        // Successful candidates leave the array even if transport admission fails.
        // Refill only those slots so other candidates retain their NAT mappings.
        udp_array.start().await?;
        Ok(udp_array)
    }

    async fn get_base_port_for_easy_sym(&self, my_nat_info: UdpNatType) -> Option<u16> {
        // Both symmetric families allocate their public mapping from a
        // per-destination sequence, so the STUN-observed port is a usable
        // window anchor for either. Restricting this to easy-sym was what kept
        // hard-symmetric pairs on the blind random scan (no prediction window
        // was ever built, so the fixed-step rendezvous targets were never
        // consulted). Easy-sym behaviour is unchanged: it already returned the
        // same value here.
        if my_nat_info.is_sym() {
            match self.stun.get_udp_port_mapping(0).await {
                Ok(addr) => Some(addr.port()),
                ret => {
                    tracing::warn!(
                        ?ret,
                        ?my_nat_info,
                        "failed to get udp port mapping for symmetric NAT"
                    );
                    None
                }
            }
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn remote_send_hole_punch_packet_predictable(
        signaling: Arc<S>,
        dst_peer_id: PeerId,
        base_port_for_easy_sym: Option<u16>,
        my_nat_info: UdpNatType,
        remote_mapped_addr: SocketAddr,
        public_ips: Vec<Ipv4Addr>,
        tid: u32,
        scan_window: u16,
        predicted_ports: Vec<u16>,
        advertised_step: Option<i16>,
    ) {
        let inc = match my_nat_info.get_inc_of_easy_sym() {
            Some(inc) => inc,
            // Hard-symmetric mapping is not a single "incrementing vs
            // decrementing" sequence: its stride is learned and advertised
            // separately (`advertised_step`), and the flat window is only a
            // fallback. Treat it as increasing so the fallback scan still runs
            // instead of silently returning without sending anything.
            None if my_nat_info.is_sym() => true,
            None => return,
        };
        let req = SendPunchPacketEasySym {
            listener_mapped_addr: remote_mapped_addr,
            public_ips,
            transaction_id: tid,
            base_port_num: base_port_for_easy_sym.unwrap() as u32,
            max_port_num: scan_window as u32,
            is_incremental: inc,
            predicted_ports,
            // A6: advertise our own learned stride so the peer converges
            // immediately instead of re-deriving it from the base sequence.
            advertised_step,
        };
        tracing::debug!(?req, "send punch packet for easy sym start");
        let ret = signaling.send_punch_packet_easy_sym(dst_peer_id, req).await;
        tracing::debug!(?ret, "send punch packet for easy sym return");
    }

    #[allow(clippy::too_many_arguments)]
    async fn remote_send_hole_punch_packet_random(
        signaling: Arc<S>,
        dst_peer_id: PeerId,
        remote_mapped_addr: SocketAddr,
        public_ips: Vec<Ipv4Addr>,
        tid: u32,
        round: u32,
        port_index: u32,
        start_delay_ms: u32,
        predicted_ports: Vec<u16>,
    ) -> Option<u32> {
        let req = SendPunchPacketHardSym {
            listener_mapped_addr: remote_mapped_addr,
            public_ips,
            transaction_id: tid,
            round,
            port_index,
            start_delay_ms,
            predicted_ports,
        };
        tracing::debug!(?req, "send punch packet for hard sym start");
        match signaling.send_punch_packet_hard_sym(dst_peer_id, req).await {
            Err(e) => {
                tracing::error!(?e, "failed to send punch packet for hard sym");
                None
            }
            Ok(resp) => Some(resp.next_port_index),
        }
    }

    async fn check_hole_punch_result<T>(
        &self,
        udp_array: &Arc<UdpSocketArray<R>>,
        packet: &[u8],
        tid: u32,
        remote_mapped_addr: SocketAddr,
        punch_task: &AbortOnDropHandle<T>,
    ) -> anyhow::Result<Option<UdpPunchSocket>> {
        let mut ret_socket = None;
        let mut finish_time: Option<Instant> = None;
        while finish_time.is_none() || finish_time.as_ref().unwrap().elapsed().as_millis() < 1000 {
            udp_array.send_with_all(packet, remote_mapped_addr).await?;

            crate::foundation::time::sleep(std::time::Duration::from_millis(200)).await;

            if finish_time.is_none() && punch_task.is_finished() {
                finish_time = Some(Instant::now());
            }

            let Some(socket) = udp_array.try_fetch_punched_socket(tid) else {
                tracing::debug!("no punched socket found, wait for more time");
                continue;
            };

            match self
                .runtime
                .connect_with_socket(socket.socket.clone(), remote_mapped_addr)
                .await
            {
                Ok(socket) => {
                    ret_socket.replace(socket);
                    break;
                }
                Err(e) => {
                    tracing::error!(?e, "failed to connect with socket");
                    udp_array.add_new_socket(socket.socket).await?;
                    continue;
                }
            }
        }

        Ok(ret_socket)
    }

    #[tracing::instrument(err(level = tracing::Level::ERROR), skip(self))]
    pub async fn do_hole_punching(
        &self,
        dst_peer_id: PeerId,
        round: u32,
        last_port_idx: &mut usize,
        my_nat_info: UdpNatType,
    ) -> UdpHolePunchClientResult<Option<UdpPunchSocket>> {
        let udp_array = self.prepare_udp_array().await?;

        // Ensure our own punch listener exists and is published *before* asking
        // the peer where it listens. The peer warms toward whatever endpoint we
        // send, and under strict address+port-dependent filtering that mapping's
        // only admitted source becomes this exact address. Advertising a
        // throwaway STUN port (the listener created later by the peer's request)
        // left the peer's warm pinned to a mapping we never punch from.
        let requester_mapped_addr = match self.signaling.ensure_local_punch_listener().await {
            Some(addr) => Some(addr),
            None => self.runtime.primary_punch_listener().or(self
                .stun
                .get_udp_port_mapping(0)
                .await
                .ok()),
        };

        let resp = self
            .signaling
            .select_punch_listener(
                dst_peer_id,
                SelectPunchListener {
                    force_new: false,
                    prefer_port_mapping: true,
                    transaction_id: None,
                    requester_mapped_addr,
                },
            )
            .await?;

        let remote_mapped_addr = resp.listener_mapped_addr;

        if self.try_direct_connect.load(Ordering::Relaxed) {
            let socket = self.runtime.bind_direct_connect_udp().await?;
            if let Ok(socket) = self
                .runtime
                .connect_with_socket(socket, remote_mapped_addr)
                .await
            {
                return Ok(Some(socket));
            }
        }

        let stun_info = self.stun.get_stun_info();
        let public_ips: Vec<Ipv4Addr> = stun_info
            .public_ip
            .iter()
            .filter_map(|x| x.parse().ok())
            .collect();
        if public_ips.is_empty() {
            return Err(anyhow::anyhow!("failed to get public ips").into());
        }

        let tid = rand::thread_rng().r#gen();
        let packet = new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN).into_bytes();
        udp_array.add_intreast_tid(tid);
        defer! { udp_array.remove_intreast_tid(tid); }

        let port_index = *last_port_idx as u32;
        let base_port_for_easy_sym = self.get_base_port_for_easy_sym(my_nat_info).await;
        // Compute the ranked prediction window once (the predictor advances its
        // rolling history on each call, so it must not be called twice). It is
        // shared by the predictable (easy-sym) path and the random (hard-sym)
        // path, so the peer's server can sweep our exact window either way.
        let predicted_window: Vec<u16> = if self.punch_predictably.load(Ordering::Relaxed) {
            base_port_for_easy_sym
                .map(|base| self.predicted_ports_for_easy_sym(base))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        udp_array.send_with_all(&packet, remote_mapped_addr).await?;

        if let Some(base_port_for_easy_sym) = base_port_for_easy_sym {
            // Build the outbound candidate list from the port model (learns the
            // peer's stride/direction/consumption) when trained, else fall back
            // to the fixed window the server would otherwise scan.
            let signaling = self.signaling.clone();
            let punch_task = AbortOnDropHandle::new(tokio::spawn(
                Self::remote_send_hole_punch_packet_predictable(
                    signaling,
                    dst_peer_id,
                    Some(base_port_for_easy_sym),
                    my_nat_info,
                    remote_mapped_addr,
                    public_ips.clone(),
                    tid,
                    self.tuning.easy_sym_scan_window,
                    predicted_window.clone(),
                    self.predictor_learned_step(),
                ),
            ));
            let ret_socket = self
                .check_hole_punch_result(&udp_array, &packet, tid, remote_mapped_addr, &punch_task)
                .await?;

            let task_ret = punch_task.await;
            tracing::debug!(?ret_socket, ?task_ret, "predictable punch task got result");
            if let Some(socket) = ret_socket {
                return Ok(Some(socket));
            }
        }

        let signaling = self.signaling.clone();
        let punch_task =
            AbortOnDropHandle::new(tokio::spawn(Self::remote_send_hole_punch_packet_random(
                signaling,
                dst_peer_id,
                remote_mapped_addr,
                public_ips.clone(),
                tid,
                round,
                port_index,
                self.tuning.rendezvous_lead_ms,
                predicted_window,
            )));
        let ret_socket = self
            .check_hole_punch_result(&udp_array, &packet, tid, remote_mapped_addr, &punch_task)
            .await?;

        let punch_task_result = punch_task.await;
        tracing::debug!(?punch_task_result, ?ret_socket, "punch task got result");

        if let Ok(Some(next_port_idx)) = punch_task_result {
            *last_port_idx = next_port_idx as usize;
        } else {
            *last_port_idx = rand::random();
        }

        Ok(ret_socket)
    }
}

pub struct UdpBothEasySymPunchClient<R, S>
where
    R: UdpHolePunchRuntime,
    S: UdpHolePunchSignaling + 'static,
{
    runtime: Arc<R>,
    signaling: Arc<S>,
    stun: Arc<dyn StunInfoProvider>,
    /// Cross-round adaptive predictor for the peer's allocation stride. The
    /// client is long-lived, so learning persists between punch attempts.
    predictor: StdMutex<ModeledPortPredictor>,
    tuning: PunchTuning,
}

impl<R, S> UdpBothEasySymPunchClient<R, S>
where
    R: UdpHolePunchRuntime,
    S: UdpHolePunchSignaling + 'static,
{
    /// Convenience constructor using the process-wide tuning. The connector
    /// builds via [`with_tuning`]; kept for callers/tests that want the default.
    ///
    /// Non-algorithm: test/convenience constructor (P2WLAN governance/② layer),
    /// not a punch-strategy algorithm.
    #[allow(dead_code)]
    pub fn new(runtime: Arc<R>, signaling: Arc<S>, stun: Arc<dyn StunInfoProvider>) -> Self {
        Self::with_tuning(runtime, signaling, stun, super::tuning::global_tuning())
    }

    pub fn with_tuning(
        runtime: Arc<R>,
        signaling: Arc<S>,
        stun: Arc<dyn StunInfoProvider>,
        tuning: PunchTuning,
    ) -> Self {
        Self {
            runtime,
            signaling,
            stun,
            predictor: StdMutex::new(ModeledPortPredictor::new()),
            tuning,
        }
    }

    #[tracing::instrument(ret, skip(self))]
    /// B5: network-change / reconnect hook for the both-easy-sym client.
    ///
    /// This client holds a `ModeledPortPredictor`, but only the sym-to-cone
    /// client exposed a reset hook, so a stale model could survive a network
    /// change here. Mirrors `UdpSymToConePunchClient::reset_predictor`.
    pub fn reset_predictor(&self) {
        self.predictor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reset();
    }

    pub async fn do_hole_punching(
        &self,
        dst_peer_id: PeerId,
        my_nat_info: UdpNatType,
        peer_nat_info: UdpNatType,
        is_busy: &mut bool,
    ) -> UdpHolePunchClientResult<Option<UdpPunchSocket>> {
        *is_busy = false;

        let udp_array = UdpSocketArray::new_with_context(
            self.tuning.both_easy_sym_socket_count,
            self.runtime.clone(),
            self.runtime.socket_context(),
        );
        udp_array.start().await?;

        let cur_mapped_addr = self.stun.get_udp_port_mapping(0).await?;
        let my_public_ip = match cur_mapped_addr.ip() {
            IpAddr::V4(v4) => v4,
            _ => {
                return Err(anyhow::anyhow!("ipv6 is not supported").into());
            }
        };
        let me_is_incremental = my_nat_info
            .get_inc_of_easy_sym()
            .ok_or(anyhow::anyhow!("me_is_incremental is required"))?;
        let peer_is_incremental = peer_nat_info
            .get_inc_of_easy_sym()
            .ok_or(anyhow::anyhow!("peer_is_incremental is required"))?;

        let tid = rand::random();
        udp_array.add_intreast_tid(tid);

        let remote_ret = self
            .signaling
            .send_punch_packet_both_easy_sym(
                dst_peer_id,
                SendPunchPacketBothEasySym {
                    transaction_id: tid,
                    public_ip: my_public_ip,
                    dst_port_num: apply_peer_easy_sym_port_offset(
                        cur_mapped_addr.port(),
                        me_is_incremental,
                    ) as u32,
                    udp_socket_count: self.tuning.both_easy_sym_socket_count as u32,
                    wait_time_ms: REMOTE_WAIT_TIME_MS as u32,
                },
            )
            .await?;

        if remote_ret.is_busy {
            *is_busy = true;
            return Err(anyhow::anyhow!("remote is busy").into());
        }

        let mut remote_mapped_addr = remote_ret
            .base_mapped_addr
            .ok_or(anyhow::anyhow!("remote_mapped_addr is required"))?;

        let now = Instant::now();
        let punch_packet = new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN).into_bytes();
        // Feed the peer's freshly advertised base into the adaptive predictor
        // (learns stride length + allocation direction across rounds), then use
        // its candidate list instead of a fixed window.
        let scan_ports = {
            let mut pred = self
                .predictor
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pred.observe_base(remote_mapped_addr.port());
            let candidates = pred.candidates(
                remote_mapped_addr.port(),
                peer_is_incremental,
                self.tuning.easy_sym_scan_window,
            );
            // Bound the window while preserving the top hypotheses and the far
            // edge (ported P2WLAN `bounded_prediction_window`).
            super::hard_hard::plan::bounded_prediction_window(
                &candidates,
                self.tuning.max_predicted_ports,
            )
        };
        let mut scan_cursor = 0usize;
        tracing::debug!(
            ?remote_mapped_addr,
            ?remote_ret,
            candidates = scan_ports.len(),
            "start adaptive window scan for both easy sym"
        );

        while now.elapsed().as_millis() < (REMOTE_WAIT_TIME_MS + 1000).into() {
            for _ in 0..self.tuning.easy_sym_scan_ports_per_tick {
                let port = scan_ports[scan_cursor];
                scan_cursor += 1;
                if scan_cursor >= scan_ports.len() {
                    scan_cursor = 0;
                }
                remote_mapped_addr.set_port(port);
                udp_array
                    .send_with_all(&punch_packet, remote_mapped_addr)
                    .await?;
            }

            crate::foundation::time::sleep(std::time::Duration::from_millis(100)).await;

            let Some(socket) = udp_array.try_fetch_punched_socket(tid) else {
                tracing::trace!(
                    ?remote_mapped_addr,
                    ?tid,
                    "no punched socket found, send some more hole punch packets"
                );
                continue;
            };

            // The peer address that answered is the real mapping; probe that
            // exact endpoint from now on instead of a predicted port.
            let punched_remote = socket.remote_addr;
            tracing::info!(
                ?socket,
                ?punched_remote,
                ?tid,
                "got punched socket in both easy sym"
            );

            for _ in 0..2 {
                // The peer may still be receiving raw HolePunch packets. Keep
                // probing this candidate until it switches to a session listener.
                send_from_local(socket.socket.as_ref(), &punch_packet, punched_remote).await?;
                let connect = self
                    .runtime
                    .connect_with_socket(socket.socket.clone(), punched_remote);
                tokio::pin!(connect);
                loop {
                    tokio::select! {
                        result = &mut connect => {
                            match result {
                                Ok(socket) => return Ok(Some(socket)),
                                Err(e) => tracing::error!(?e, "failed to connect with socket"),
                            }
                            break;
                        }
                        _ = crate::foundation::time::sleep(std::time::Duration::from_millis(200)) => {
                            send_from_local(socket.socket.as_ref(), &punch_packet, punched_remote).await?;
                        }
                    }
                }
            }
            udp_array.add_new_socket(socket.socket).await?;
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use async_trait::async_trait;

    use super::*;
    use crate::{
        connectivity::hole_punch::udp::common::{EASY_SYM_SCAN_WINDOW, easy_sym_scan_ports},
        proto::common::{NatType, StunInfo},
        socket::udp::VirtualUdpSocket,
    };

    impl<R, S> UdpSymToConePunchClient<R, S>
    where
        R: UdpHolePunchRuntime,
        S: UdpHolePunchSignaling + 'static,
    {
        fn set_try_direct_connect(&self, enabled: bool) {
            self.try_direct_connect.store(enabled, Ordering::Relaxed);
        }
    }

    struct MockSocket {
        local_addr: SocketAddr,
        incoming: std::sync::Mutex<std::collections::VecDeque<(Vec<u8>, SocketAddr)>>,
        incoming_notify: tokio::sync::Notify,
        sent: std::sync::Mutex<Vec<(Vec<u8>, SocketAddr)>>,
        drop_syn_packets: AtomicUsize,
        required_punch_packets: AtomicUsize,
    }

    #[async_trait]
    impl VirtualUdpSocket for MockSocket {
        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok(self.local_addr)
        }

        async fn send_to(&self, data: &[u8], addr: SocketAddr) -> io::Result<usize> {
            self.sent.lock().unwrap().push((data.to_vec(), addr));
            if crate::packet::hole_punch_packet_tid(data, HOLE_PUNCH_PACKET_BODY_LEN).is_some()
                && self.required_punch_packets.load(Ordering::Relaxed) != 0
            {
                self.required_punch_packets.fetch_sub(1, Ordering::Relaxed);
                self.incoming
                    .lock()
                    .unwrap()
                    .push_back((data.to_vec(), addr));
                self.incoming_notify.notify_one();
            }
            if data.len() == 16 && data[4] == crate::packet::UdpPacketType::Syn as u8 {
                if self.required_punch_packets.load(Ordering::Relaxed) != 0 {
                    return Ok(data.len());
                }
                if self.drop_syn_packets.load(Ordering::Relaxed) != 0 {
                    self.drop_syn_packets.fetch_sub(1, Ordering::Relaxed);
                    return Ok(data.len());
                }
                let conn_id = u32::from_le_bytes(data[..4].try_into().unwrap());
                let magic = u64::from_le_bytes(data[8..].try_into().unwrap());
                self.incoming.lock().unwrap().push_back((
                    crate::socket::udp::new_sack_packet(conn_id, magic)
                        .into_bytes()
                        .to_vec(),
                    addr,
                ));
                self.incoming_notify.notify_one();
            }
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

    struct MockRuntime {
        bind_count: AtomicUsize,
        resolve_count: AtomicUsize,
        bind_options: tokio::sync::Mutex<Vec<UdpBindOptions>>,
        sockets: std::sync::Mutex<Vec<std::sync::Weak<MockSocket>>>,
        drop_syn_packets: usize,
        required_punch_packets: usize,
    }

    impl MockRuntime {
        fn new() -> Self {
            Self {
                bind_count: AtomicUsize::new(0),
                resolve_count: AtomicUsize::new(0),
                bind_options: tokio::sync::Mutex::new(Vec::new()),
                sockets: std::sync::Mutex::new(Vec::new()),
                drop_syn_packets: 0,
                required_punch_packets: 0,
            }
        }
    }

    #[async_trait]
    impl UdpHolePunchRuntime for MockRuntime {
        type Socket = MockSocket;

        async fn bind_udp(&self, options: UdpBindOptions) -> anyhow::Result<Arc<Self::Socket>> {
            self.bind_options.lock().await.push(options);
            let bind_idx = self.bind_count.fetch_add(1, Ordering::Relaxed);
            let socket = Arc::new(MockSocket {
                local_addr: SocketAddr::from(([127, 0, 0, 1], 10000 + bind_idx as u16)),
                incoming: std::sync::Mutex::new(std::collections::VecDeque::new()),
                incoming_notify: tokio::sync::Notify::new(),
                sent: std::sync::Mutex::new(Vec::new()),
                drop_syn_packets: AtomicUsize::new(self.drop_syn_packets),
                required_punch_packets: AtomicUsize::new(self.required_punch_packets),
            });
            self.sockets.lock().unwrap().push(Arc::downgrade(&socket));
            Ok(socket)
        }

        async fn resolve_udp_public_addr(
            &self,
            socket: Arc<Self::Socket>,
        ) -> anyhow::Result<super::super::UdpResolvedPublicAddr> {
            assert_eq!(socket.local_addr()?.port(), 10000);
            self.resolve_count.fetch_add(1, Ordering::Relaxed);
            Ok(super::super::UdpResolvedPublicAddr {
                mapped_addr: SocketAddr::from(([203, 0, 113, 1], 40000)),
                port_mapping_lease: None,
            })
        }

        async fn create_listener(
            &self,
            _prefer_port_mapping: bool,
        ) -> anyhow::Result<super::super::UdpPunchListener<Self::Socket>> {
            unimplemented!("not used by cone client tests")
        }

        async fn create_port_bound_listener(
            &self,
            _port: u16,
        ) -> anyhow::Result<super::super::UdpPunchListener<Self::Socket>> {
            unimplemented!("not used by cone client tests")
        }

        async fn connect_with_socket(
            &self,
            socket: Arc<Self::Socket>,
            remote: SocketAddr,
        ) -> anyhow::Result<UdpPunchSocket> {
            let layer = Arc::new(crate::socket::udp::UdpSessionLayer::new(socket));
            let session = layer.connect(remote).await?;
            Ok(UdpPunchSocket::new(session, remote, layer))
        }
    }

    #[derive(Default)]
    struct MockStunInfoProvider {
        port_mapping_count: AtomicUsize,
    }

    #[async_trait]
    impl StunInfoProvider for MockStunInfoProvider {
        fn get_stun_info(&self) -> StunInfo {
            StunInfo {
                public_ip: vec!["127.0.0.1".to_string()],
                ..Default::default()
            }
        }

        async fn get_udp_port_mapping(&self, _port: u16) -> anyhow::Result<SocketAddr> {
            self.port_mapping_count.fetch_add(1, Ordering::Relaxed);
            Ok(SocketAddr::from(([203, 0, 113, 1], 10000)))
        }

        async fn get_tcp_port_mapping(&self, _port: u16) -> anyhow::Result<SocketAddr> {
            unreachable!("TCP mapping is not used by UDP hole-punch tests")
        }

        fn update_stun_info(&self) {}
    }

    struct RejectingSignaling;

    #[async_trait]
    impl UdpHolePunchSignaling for RejectingSignaling {
        async fn select_punch_listener(
            &self,
            _dst_peer_id: PeerId,
            _request: SelectPunchListener,
        ) -> Result<super::super::SelectPunchListenerResponse, UdpHolePunchSignalError> {
            Err(UdpHolePunchSignalError::InvalidServiceKey)
        }

        async fn send_punch_packet_cone(
            &self,
            _dst_peer_id: PeerId,
            _request: SendPunchPacketCone,
        ) -> Result<(), UdpHolePunchSignalError> {
            Ok(())
        }

        async fn send_punch_packet_hard_sym(
            &self,
            _dst_peer_id: PeerId,
            _request: super::super::SendPunchPacketHardSym,
        ) -> Result<super::super::SendPunchPacketHardSymResponse, UdpHolePunchSignalError> {
            unimplemented!("not used by cone client tests")
        }

        async fn send_punch_packet_easy_sym(
            &self,
            _dst_peer_id: PeerId,
            _request: super::super::SendPunchPacketEasySym,
        ) -> Result<(), UdpHolePunchSignalError> {
            unimplemented!("not used by cone client tests")
        }

        async fn send_punch_packet_both_easy_sym(
            &self,
            _dst_peer_id: PeerId,
            _request: super::super::SendPunchPacketBothEasySym,
        ) -> Result<super::super::SendPunchPacketBothEasySymResponse, UdpHolePunchSignalError>
        {
            unimplemented!("not used by cone client tests")
        }

        async fn exchange_hard_hard_plan(
            &self,
            _dst_peer_id: PeerId,
            _request: super::super::ExchangeHardHardPlan,
        ) -> Result<super::super::ExchangeHardHardPlanResponse, UdpHolePunchSignalError> {
            unimplemented!("not used by cone client tests")
        }
    }

    #[tokio::test]
    async fn cone_punch_does_not_bind_or_resolve_before_listener_rpc_succeeds() {
        let runtime = Arc::new(MockRuntime::new());
        let signaling = Arc::new(RejectingSignaling);

        let err = punch_cone_to_cone(runtime.clone(), signaling, 2)
            .await
            .unwrap_err();

        assert!(matches!(
            err,
            UdpHolePunchClientError::Signaling(UdpHolePunchSignalError::InvalidServiceKey)
        ));
        assert_eq!(runtime.bind_count.load(Ordering::Relaxed), 0);
        assert_eq!(runtime.resolve_count.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn default_direct_connect_bind_uses_direct_connect_purpose() {
        let runtime = MockRuntime::new();

        let socket = runtime.bind_direct_connect_udp().await.unwrap();

        assert_eq!(socket.local_addr().unwrap().port(), 10000);
        let bind_options = runtime.bind_options.lock().await;
        assert_eq!(
            bind_options.as_slice(),
            &[UdpBindOptions::direct_connect().with_ip_version(crate::socket::IpVersion::V4)]
        );
    }

    struct RecordingSignaling {
        listener_requests: tokio::sync::Mutex<Vec<SelectPunchListener>>,
        confirm_transaction_id: bool,
        easy_requests: tokio::sync::Mutex<Vec<SendPunchPacketEasySym>>,
        hard_requests: tokio::sync::Mutex<Vec<SendPunchPacketHardSym>>,
        both_requests: tokio::sync::Mutex<Vec<SendPunchPacketBothEasySym>>,
        both_response: super::super::SendPunchPacketBothEasySymResponse,
        hard_hard_requests: tokio::sync::Mutex<Vec<super::super::ExchangeHardHardPlan>>,
        hard_hard_response: super::super::ExchangeHardHardPlanResponse,
        next_port_index: u32,
    }

    #[tokio::test]
    async fn cone_connects_without_reverse_hole_punch_and_retries_dropped_syn() {
        for (drop_syn_packets, confirm_transaction_id) in
            [(0, true), (1, true), (0, false), (1, false)]
        {
            let mut runtime = MockRuntime::new();
            runtime.drop_syn_packets = drop_syn_packets;
            let runtime = Arc::new(runtime);
            let mut signaling = RecordingSignaling::new(0);
            signaling.confirm_transaction_id = confirm_transaction_id;
            let signaling = Arc::new(signaling);
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                punch_cone_to_cone(runtime.clone(), signaling.clone(), 2),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
            assert_eq!(runtime.bind_count.load(Ordering::Relaxed), 1);
            assert_eq!(runtime.resolve_count.load(Ordering::Relaxed), 1);
            let tid = signaling.listener_requests.lock().await[0]
                .transaction_id
                .unwrap();
            let socket = runtime.sockets.lock().unwrap()[0].upgrade().unwrap();
            let sent = socket.sent.lock().unwrap();
            let syns = sent
                .iter()
                .filter(|(packet, _)| packet[4] == crate::packet::UdpPacketType::Syn as u8)
                .count();
            assert_eq!(syns, drop_syn_packets + 1);
            assert!(sent.iter().any(|(packet, _)| {
                crate::packet::hole_punch_packet_tid(packet, HOLE_PUNCH_PACKET_BODY_LEN)
                    == Some(tid)
            }));
            assert!(
                sent.iter()
                    .all(|(_, addr)| *addr == SocketAddr::from(([127, 0, 0, 1], 30000)))
            );
            drop(sent);
            drop(result);
        }
    }

    #[tokio::test]
    async fn cancelling_cone_connect_releases_socket_and_receive_task() {
        let mut runtime = MockRuntime::new();
        runtime.drop_syn_packets = usize::MAX;
        let runtime = Arc::new(runtime);
        let task_runtime = runtime.clone();
        let task = tokio::spawn(async move {
            punch_cone_to_cone(task_runtime, Arc::new(RecordingSignaling::new(0)), 2).await
        });
        let socket = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let socket = runtime
                    .sockets
                    .lock()
                    .unwrap()
                    .first()
                    .and_then(std::sync::Weak::upgrade);
                if let Some(socket) = socket
                    && socket
                        .sent
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(packet, _)| packet[4] == crate::packet::UdpPacketType::Syn as u8)
                {
                    break socket;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let weak = Arc::downgrade(&socket);
        drop(socket);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while weak.upgrade().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    impl RecordingSignaling {
        fn new(next_port_index: u32) -> Self {
            Self {
                listener_requests: tokio::sync::Mutex::new(Vec::new()),
                confirm_transaction_id: true,
                easy_requests: tokio::sync::Mutex::new(Vec::new()),
                hard_requests: tokio::sync::Mutex::new(Vec::new()),
                both_requests: tokio::sync::Mutex::new(Vec::new()),
                both_response: super::super::SendPunchPacketBothEasySymResponse {
                    is_busy: false,
                    base_mapped_addr: Some(SocketAddr::from(([127, 0, 0, 1], 40144))),
                },
                hard_hard_requests: tokio::sync::Mutex::new(Vec::new()),
                hard_hard_response: super::super::ExchangeHardHardPlanResponse::default(),
                next_port_index,
            }
        }

        fn with_both_response(
            mut self,
            both_response: super::super::SendPunchPacketBothEasySymResponse,
        ) -> Self {
            self.both_response = both_response;
            self
        }
    }

    #[async_trait]
    impl UdpHolePunchSignaling for RecordingSignaling {
        async fn select_punch_listener(
            &self,
            _dst_peer_id: PeerId,
            request: SelectPunchListener,
        ) -> Result<super::super::SelectPunchListenerResponse, UdpHolePunchSignalError> {
            let transaction_id = self
                .confirm_transaction_id
                .then_some(request.transaction_id)
                .flatten();
            self.listener_requests.lock().await.push(request);
            Ok(super::super::SelectPunchListenerResponse {
                listener_mapped_addr: SocketAddr::from(([127, 0, 0, 1], 30000)),
                transaction_id,
            })
        }

        async fn send_punch_packet_cone(
            &self,
            _dst_peer_id: PeerId,
            _request: SendPunchPacketCone,
        ) -> Result<(), UdpHolePunchSignalError> {
            Ok(())
        }

        async fn send_punch_packet_hard_sym(
            &self,
            _dst_peer_id: PeerId,
            request: SendPunchPacketHardSym,
        ) -> Result<super::super::SendPunchPacketHardSymResponse, UdpHolePunchSignalError> {
            self.hard_requests.lock().await.push(request);
            Ok(super::super::SendPunchPacketHardSymResponse {
                next_port_index: self.next_port_index,
            })
        }

        async fn send_punch_packet_easy_sym(
            &self,
            _dst_peer_id: PeerId,
            request: SendPunchPacketEasySym,
        ) -> Result<(), UdpHolePunchSignalError> {
            self.easy_requests.lock().await.push(request);
            Ok(())
        }

        async fn send_punch_packet_both_easy_sym(
            &self,
            _dst_peer_id: PeerId,
            request: SendPunchPacketBothEasySym,
        ) -> Result<super::super::SendPunchPacketBothEasySymResponse, UdpHolePunchSignalError>
        {
            self.both_requests.lock().await.push(request);
            Ok(self.both_response.clone())
        }

        async fn exchange_hard_hard_plan(
            &self,
            _dst_peer_id: PeerId,
            request: super::super::ExchangeHardHardPlan,
        ) -> Result<super::super::ExchangeHardHardPlanResponse, UdpHolePunchSignalError> {
            self.hard_hard_requests.lock().await.push(request);
            Ok(self.hard_hard_response.clone())
        }
    }

    #[tokio::test]
    async fn sym_to_cone_easy_sym_uses_port_mapping_in_predictable_request() {
        let runtime = Arc::new(MockRuntime::new());
        let signaling = Arc::new(RecordingSignaling::new(42));
        let stun = Arc::new(MockStunInfoProvider::default());
        let client = UdpSymToConePunchClient::new(runtime.clone(), signaling.clone(), stun.clone());
        client.set_try_direct_connect(false);

        let mut last_port_idx = 7;
        let ret = client
            .do_hole_punching(2, 3, &mut last_port_idx, NatType::SymmetricEasyInc.into())
            .await
            .unwrap();

        assert!(ret.is_none());
        // Two lookups now: one for the punch base port, one to advertise our
        // observed endpoint so the peer can warm its listener toward us.
        assert_eq!(stun.port_mapping_count.load(Ordering::Relaxed), 2);

        let easy_requests = signaling.easy_requests.lock().await;
        assert_eq!(easy_requests.len(), 1);
        let req = &easy_requests[0];
        assert_eq!(
            req.listener_mapped_addr,
            SocketAddr::from(([127, 0, 0, 1], 30000))
        );
        assert_eq!(req.public_ips, vec![Ipv4Addr::new(127, 0, 0, 1)]);
        assert_eq!(req.base_port_num, 10000);
        assert_eq!(
            req.max_port_num,
            PunchTuning::default().easy_sym_scan_window as u32
        );
        assert!(req.is_incremental);

        let hard_requests = signaling.hard_requests.lock().await;
        assert_eq!(hard_requests.len(), 1);
        assert_eq!(last_port_idx, 42);
        drop(hard_requests);
        drop(easy_requests);

        client
            .do_hole_punching(2, 4, &mut last_port_idx, NatType::SymmetricEasyInc.into())
            .await
            .unwrap();
        // Two do_hole_punching rounds, two lookups each (base port + the
        // observed endpoint advertised so the peer can warm its listener).
        assert_eq!(stun.port_mapping_count.load(Ordering::Relaxed), 4);
        assert_eq!(
            runtime.bind_count.load(Ordering::Relaxed),
            PunchTuning::default().hard_sym_socket_count
        );
    }

    #[tokio::test]
    async fn sym_to_cone_hard_sym_sends_random_request_and_updates_port_index() {
        let runtime = Arc::new(MockRuntime::new());
        let signaling = Arc::new(RecordingSignaling::new(321));
        let stun = Arc::new(MockStunInfoProvider::default());
        let client = UdpSymToConePunchClient::new(runtime.clone(), signaling.clone(), stun.clone());
        client.set_try_direct_connect(false);

        let mut last_port_idx = 123;
        let ret = client
            .do_hole_punching(2, 4, &mut last_port_idx, NatType::Symmetric.into())
            .await
            .unwrap();

        assert!(ret.is_none());
        // P6: a hard-symmetric peer now anchors on its STUN-observed mapping.
        // Two lookups: the punch base port, plus the observed endpoint we
        // advertise so the peer can warm its listener toward us.
        assert_eq!(stun.port_mapping_count.load(Ordering::Relaxed), 2);
        // The predictable-framed request goes out because a base port now
        // exists; the random hard-sym request is still issued for the sweep.
        assert_eq!(signaling.easy_requests.lock().await.len(), 1);

        let hard_requests = signaling.hard_requests.lock().await;
        assert_eq!(hard_requests.len(), 1);
        let req = &hard_requests[0];
        assert_eq!(
            req.listener_mapped_addr,
            SocketAddr::from(([127, 0, 0, 1], 30000))
        );
        assert_eq!(req.public_ips, vec![Ipv4Addr::new(127, 0, 0, 1)]);
        assert_eq!(req.round, 4);
        assert_eq!(req.port_index, 123);
        assert_eq!(last_port_idx, 321);
    }

    #[test]
    fn both_easy_sym_port_offset_stays_in_valid_port_range() {
        for (base, incremental, expected) in [
            (10000, true, 10020),
            (10000, false, 9980),
            (65516, true, 65535),
            (65530, true, 65535),
            (65535, true, 65535),
            (20, false, 1),
            (10, false, 1),
            (1, false, 1),
        ] {
            assert_eq!(apply_peer_easy_sym_port_offset(base, incremental), expected);
        }
    }

    #[test]
    fn easy_sym_scan_ports_is_bounded_interleaved_and_in_range() {
        let base = 30000;
        let ports = easy_sym_scan_ports(base, true);

        // Base is always the first candidate so a correct single-point guess
        // still wins immediately.
        assert_eq!(ports[0], base);
        // Expected direction is tried first at each distance.
        assert_eq!(ports[1], base + 1);
        assert_eq!(ports[2], base - 1);
        // No port below 1 and no duplicates (saturation at the range edges).
        assert!(ports.iter().all(|p| *p >= 1));
        let mut seen = std::collections::HashSet::new();
        assert!(ports.iter().all(|p| seen.insert(*p)));
        // Window stays within the configured radius.
        assert!(
            ports
                .iter()
                .all(|p| (*p as i32 - base as i32).abs() <= EASY_SYM_SCAN_WINDOW as i32)
        );
    }

    #[test]
    fn easy_sym_scan_ports_handles_low_and_high_base() {
        let low = easy_sym_scan_ports(1, false);
        assert_eq!(low[0], 1);
        assert!(low.iter().all(|p| *p >= 1));

        let high = easy_sym_scan_ports(65535, true);
        assert_eq!(high[0], 65535);
        assert!(high.iter().all(|p| (1..=65535).contains(p)));
    }

    #[tokio::test]
    async fn sym_to_cone_replenishes_candidates_after_connected_socket_is_dropped() {
        let runtime = Arc::new(MockRuntime::new());
        let client = UdpSymToConePunchClient::new(
            runtime.clone(),
            Arc::new(RecordingSignaling::new(0)),
            Arc::new(MockStunInfoProvider::default()),
        );
        let array = client.prepare_udp_array().await.unwrap();
        let remote = SocketAddr::from(([203, 0, 113, 1], 30000));

        for tid in 0..=PunchTuning::default().hard_sym_socket_count as u32 {
            array.add_interest_tid(tid);
            let socket = runtime
                .sockets
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .upgrade()
                .unwrap();
            socket.incoming.lock().unwrap().push_back((
                new_hole_punch_packet(tid, HOLE_PUNCH_PACKET_BODY_LEN)
                    .into_bytes()
                    .to_vec(),
                remote,
            ));
            socket.incoming_notify.notify_one();
            drop(socket);
            let punched = tokio::time::timeout(std::time::Duration::from_secs(1), async {
                loop {
                    if let Some(socket) = array.try_fetch_punched_socket(tid) {
                        break socket;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            array.remove_interest_tid(tid);
            let connected = runtime
                .connect_with_socket(punched.socket, remote)
                .await
                .unwrap();
            // Model a successful UDP handshake followed by failed peer admission.
            drop(connected);

            assert!(Arc::ptr_eq(
                &array,
                &client.prepare_udp_array().await.unwrap()
            ));
            assert_eq!(
                runtime.bind_count.load(Ordering::Relaxed),
                PunchTuning::default().hard_sym_socket_count + tid as usize + 1,
            );
        }
    }

    #[tokio::test]
    async fn both_easy_sym_keeps_probing_hit_until_remote_listener_is_ready() {
        let mut runtime = MockRuntime::new();
        // Initial probes produce a reverse hit, but the remote raw receiver
        // needs more probes before it can accept SYN as a session listener.
        runtime.required_punch_packets = 6;
        let runtime = Arc::new(runtime);
        let client = UdpBothEasySymPunchClient::new(
            runtime,
            Arc::new(RecordingSignaling::new(0)),
            Arc::new(MockStunInfoProvider::default()),
        );
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client.do_hole_punching(
                2,
                NatType::SymmetricEasyInc.into(),
                NatType::SymmetricEasyInc.into(),
                &mut false,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(result.is_some());
    }

    #[tokio::test]
    async fn both_easy_sym_sends_remote_request_and_reports_busy() {
        let runtime = Arc::new(MockRuntime::new());
        let stun = Arc::new(MockStunInfoProvider::default());
        let signaling = Arc::new(RecordingSignaling::new(0).with_both_response(
            super::super::SendPunchPacketBothEasySymResponse {
                is_busy: true,
                base_mapped_addr: None,
            },
        ));
        let client =
            UdpBothEasySymPunchClient::new(runtime.clone(), signaling.clone(), stun.clone());

        let mut is_busy = false;
        let err = client
            .do_hole_punching(
                2,
                NatType::SymmetricEasyInc.into(),
                NatType::SymmetricEasyDec.into(),
                &mut is_busy,
            )
            .await
            .unwrap_err();

        assert!(is_busy);
        assert!(err.to_string().contains("remote is busy"));
        assert_eq!(stun.port_mapping_count.load(Ordering::Relaxed), 1);
        assert_eq!(
            runtime.bind_count.load(Ordering::Relaxed),
            PunchTuning::default().both_easy_sym_socket_count
        );

        let both_requests = signaling.both_requests.lock().await;
        assert_eq!(both_requests.len(), 1);
        let req = &both_requests[0];
        assert_eq!(req.public_ip, Ipv4Addr::new(203, 0, 113, 1));
        assert_eq!(req.dst_port_num, 10020);
        assert_eq!(
            req.udp_socket_count,
            PunchTuning::default().both_easy_sym_socket_count as u32
        );
        assert_eq!(req.wait_time_ms, REMOTE_WAIT_TIME_MS as u32);
    }
}
