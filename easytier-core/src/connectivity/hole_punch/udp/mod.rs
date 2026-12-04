mod binding;
mod client;
mod common;
mod connector;
mod dedup;
mod delivery;
mod hard_hard;
mod nat_caps;
mod openp2p;
mod port_model;
mod predict;
mod probe_loop;
mod punch_listener;
mod rendezvous;
mod rpc;
mod runtime;
mod server;
mod socket_array;
mod task;
mod traversal;
mod tuning;

pub(crate) use binding::CoreUdpHolePunchService;
pub(crate) use client::{
    UdpBothEasySymPunchClient, UdpHolePunchClientError, UdpSymToConePunchClient, punch_cone_to_cone,
};
pub(crate) use common::{BLACKLIST_TIMEOUT_SEC, UdpNatType, UdpPunchClientMethod};
pub(crate) use connector::{UdpHolePunchConnector, UdpSymPunchLock};
#[allow(unused_imports)]
pub(crate) use dedup::{
    DeferredPunchClaim, PUNCH_PRIORITY_BACKGROUND, PUNCH_PRIORITY_FRESH_PREDICTION,
    PUNCH_PRIORITY_HARD_HARD, PUNCH_PRIORITY_SYNCHRONIZED, PunchAttemptDeduplicator,
    PunchCancellationReason, PunchClaimDeferredReason, PunchSessionPermit, RendezvousPunchClaim,
};
#[allow(unused_imports)]
pub(crate) use delivery::{
    BARRIER_RETRY_DELAY, DeliveryCredits, DeliveryOutcome, HARD_HARD_START_ACK_MAX_ATTEMPTS,
    QueuedCommand, deliver,
};
#[allow(unused_imports)]
pub(crate) use hard_hard::session::respond as hard_hard_respond;
#[allow(unused_imports)]
pub(crate) use hard_hard::{
    HARD_HARD_MAX_BIRTHDAY_TARGETS, HARD_HARD_MAX_PREDICTION_TARGETS, HardHardCoordination,
    HardHardOfferParameters, HardHardProbeStrategy, HardHardRole, HardHardV2Envelope,
    HardHardV2Stage, SweepSchedule, plan_digest, punch_window, punch_window_is_usable,
    response_deadline_matches, start_agreement,
};
#[allow(unused_imports)]
pub use nat_caps::{
    AllocationBehavior, FilteringBehavior, MappingBehavior, NatCapabilities, NatObservations,
};
#[allow(unused_imports)]
pub(crate) use openp2p::{
    PERM_PORT_SPACE, RAND_PORT_OFFSET, SYMMETRIC_HANDSHAKE_NUM, apply_port_offset, offset_ports,
};
#[allow(unused_imports)]
pub(crate) use port_model::{
    AllocationModel, AllocationModelKind, MAX_MONOTONIC_WINDOW_JUMP, MAX_MONOTONIC_WINDOW_PORTS,
    MappingBatch, MappingObservation, ModelRejection, PortModel, PortModelKind,
    PredictionCandidate, PredictionReason, build_model, build_model_for_batch,
    infer_allocation_model, model_is_fresh, modular_add, modular_difference, predict_ports,
    predict_ports_for_elapsed, predict_ports_with_learning,
};
#[allow(unused_imports)]
pub(crate) use predict::{LearnedPortPredictor, ModeledPortPredictor};
#[allow(unused_imports)]
pub(crate) use probe_loop::{
    DEFAULT_PROBE_ATTEMPTS, DEFAULT_PROBE_INTERVAL, ProbeLoop, run_probe_loop,
};
pub(crate) use punch_listener::{
    DEFAULT_MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS, MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS,
    ReusableUdpPunchListener, can_reuse_port_mapping_listener, can_reuse_public_listener,
    max_public_listeners, select_reusable_port_mapping_listener_idx,
    select_reusable_public_listener_idx, set_max_public_listeners, should_create_public_listener,
    should_retry_public_listener_selection,
};
#[allow(unused_imports)]
pub(crate) use rendezvous::{
    C0_RENDEZVOUS_ATTEMPTS, C0_RENDEZVOUS_DEADLINE, MICRO_WINDOW_ATTEMPTS, MICRO_WINDOW_DEADLINE,
    MICRO_WINDOW_INTERVAL, MICRO_WINDOW_MAX_TARGETS, MicroWindow, RELAY_ASSISTED_PUNCH_LEAD,
    deadline_is_stale, micro_window_targets, relay_assisted_delay, relay_assisted_punch_at_ms,
};
pub(crate) use rpc::UdpHolePunchRpcSource;
pub(crate) use runtime::{
    ExchangeHardHardPlan, ExchangeHardHardPlanResponse, ProtocolUdpHolePunchTransportSink,
    SelectPunchListener, SelectPunchListenerResponse, SendPunchPacketBothEasySym,
    SendPunchPacketBothEasySymResponse, SendPunchPacketCone, SendPunchPacketEasySym,
    SendPunchPacketHardSym, SendPunchPacketHardSymResponse, UdpHolePunchInbound,
    UdpHolePunchPeerSource, UdpHolePunchRuntime, UdpHolePunchSignalError, UdpHolePunchSignaling,
    UdpHolePunchTransportSink, UdpPunchAcceptor, UdpPunchListener, UdpPunchSocket,
    UdpResolvedPublicAddr, should_blacklist_signal_error,
};
pub(crate) use server::UdpHolePunchServer;
pub(crate) use socket_array::UdpSocketArray;
pub(crate) use task::{UdpPunchCandidate, UdpPunchTaskInfo, collect_udp_punch_tasks};
#[allow(unused_imports)]
pub(crate) use traversal::{
    NetworkHint, TraversalCapability, TraversalContext, TraversalFallback, TraversalPlan,
    TraversalStrategy, plan_traversal,
};
pub use tuning::{
    PunchIntensity, PunchTuning, global_intensity, global_tuning, set_global_intensity,
};

const fn udp_packet_len(body_len: u16) -> usize {
    crate::packet::UDP_TUNNEL_HEADER_SIZE + body_len as usize
}

/// Maximum age of a trusted fresh-mapping measurement batch (ported P2WLAN
/// `FRESH_MAPPING_MODEL_MAX_AGE`).
pub(crate) const FRESH_MAPPING_MODEL_MAX_AGE: std::time::Duration =
    std::time::Duration::from_millis(2_500);
