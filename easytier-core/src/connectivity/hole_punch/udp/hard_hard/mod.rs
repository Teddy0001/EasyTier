//! Hard↔Hard punch coordination protocol.
//!
//! Ported from P2WLAN's `client/daemon/src/lib/direct_runtime/hard_hard/`. When
//! both peers are endpoint-dependent (symmetric) neither can hand over a stable
//! mapping, so the two sides must agree on a strategy (predictable window,
//! fixed anchor, or bounded birthday sweep), a shared rendezvous time, and a
//! transcript digest before they fire. This module is the portable core:
//!
//! - [`wire`]: the offer/answer/agreement envelope carried through signaling;
//! - [`plan`]: strategy selection, punch-window validation, birthday budget and
//!   the synchronized sweep schedule;
//! - [`probe`]: the bounded sweep-packet iterator.
//!
//! It is deliberately free of EasyTier traits so it can be unit-tested in
//! isolation; the connector supplies the sockets and RPC.

pub mod candidates;
pub mod ledger;
pub mod plan;
pub mod probe;
pub mod session;
pub mod wire;
pub mod worker;

#[allow(unused_imports)]
pub use worker::{
    run_bounded_send, wait_until_punch_at, SessionCancellation, SessionOutcome,
};
#[allow(unused_imports)]
pub use candidates::{
    order_and_dedup, pair_priority, targets_from_ports, Candidate, CandidateKind,
};
#[allow(unused_imports)]
pub use ledger::{
    latest_start_for_session, ClaimFailure, HardHardCoordinatedPlan, HardHardFreshSocketIdentity,
    HardHardLedger, HardHardMeasurementObservation, HardHardSessionRecord, HardHardSessionState,
    RecoveryEpochIdentity, RecoveryEpochState,
};
#[allow(unused_imports)]
pub use session::{
    punch_lead, respond, HandshakeRejection, HandshakeToken, HandshakeTransport,
    HardHardAgreedStart, HardHardInitiator,
};

#[allow(unused_imports)]
pub use plan::{
    birthday_budget, fixed_step_rendezvous_order, fixed_step_rendezvous_targets,
    predict_for_rendezvous, punch_window, punch_window_is_usable, response_deadline_matches,
    sweep_packet_count, sweep_steps, HardHardPunchWindow, SweepSchedule,
    HARD_HARD_MAX_BIRTHDAY_TARGETS, HARD_HARD_MAX_PREDICTION_TARGETS, HARD_HARD_MIN_RESPONSE_LEAD,
    HARD_HARD_PUNCH_LEAD, HARD_HARD_RESPONSE_DEADLINE_TOLERANCE, HARD_HARD_SESSION_TTL,
    HARD_HARD_SWEEP_DEADLINE, HARD_HARD_SWEEP_INTERVAL,
};
#[allow(unused_imports)]
pub use probe::{sweep_deadline, sweep_expired, sweep_interval, SweepIterator, SweepPacket};
#[allow(unused_imports)]
pub use wire::{
    plan_digest, start_agreement, HardHardAgreedPlan, HardHardCoordination,
    HardHardOfferParameters, HardHardProbeStrategy, HardHardRole, HardHardV2Envelope,
    HardHardV2Stage,
};
