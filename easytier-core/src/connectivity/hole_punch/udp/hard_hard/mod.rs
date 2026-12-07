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

pub mod birthday;
pub mod candidates;
pub mod ledger;
pub mod pacing;
pub mod plan;
pub mod probe;
pub mod session;
pub mod sweep_stop;
pub mod wire;
pub mod worker;

#[allow(unused_imports)]
pub use birthday::{
    BIRTHDAY_COLLECT_DELAY_MS, BirthdaySocketPlan, HARD_HARD_BIRTHDAY_MAX_LEVEL,
    HARD_HARD_BIRTHDAY_WAVE_INTERVAL, HARD_HARD_BIRTHDAY_WAVES, HardHardSocketSnapshot,
    HardHardWindowStrategy, birthday_permutation_stride, hard_hard_birthday_candidates,
    hard_hard_birthday_capacity_plan, hard_hard_birthday_packets_planned,
    hard_hard_birthday_socket_count, hard_hard_birthday_socket_plan,
    hard_hard_birthday_wave_assignments, hard_hard_birthday_wave_count,
    hard_hard_fixed_anchor_wave_assignments,
};
#[allow(unused_imports)]
pub use candidates::{
    Candidate, CandidateKind, order_and_dedup, pair_priority, targets_from_ports,
};
#[allow(unused_imports)]
pub use ledger::{
    ClaimFailure, HardHardCoordinatedPlan, HardHardFreshSocketIdentity, HardHardLedger,
    HardHardMeasurementObservation, HardHardSessionRecord, HardHardSessionState,
    RecoveryEpochIdentity, RecoveryEpochState, latest_start_for_session,
};
#[allow(unused_imports)]
pub use session::{
    HandshakeRejection, HandshakeToken, HandshakeTransport, HardHardAgreedStart, HardHardInitiator,
    punch_lead, respond,
};
#[allow(unused_imports)]
pub use worker::{SessionCancellation, SessionOutcome, run_bounded_send, wait_until_punch_at};

#[allow(unused_imports)]
pub use pacing::{HARD_HARD_PROBE_SPACING, HardHardProbePacer, hard_hard_first_wave_pacing_margin};
#[allow(unused_imports)]
pub use plan::{
    HARD_HARD_LISTENER_WINDOW, HARD_HARD_MAX_BIRTHDAY_TARGETS, HARD_HARD_MAX_PREDICTION_TARGETS,
    HARD_HARD_MIN_RESPONSE_LEAD, HARD_HARD_PUNCH_LEAD, HARD_HARD_RESPONSE_DEADLINE_TOLERANCE,
    HARD_HARD_SESSION_TTL, HARD_HARD_SWEEP_DEADLINE, HARD_HARD_SWEEP_INTERVAL, HardHardPunchWindow,
    SweepSchedule, birthday_budget, fixed_step_rendezvous_order, fixed_step_rendezvous_targets,
    predict_for_rendezvous, punch_window, punch_window_is_usable, response_deadline_matches,
    sweep_packet_count, sweep_steps,
};
#[allow(unused_imports)]
pub use probe::{SweepIterator, SweepPacket, sweep_deadline, sweep_expired, sweep_interval};
#[allow(unused_imports)]
pub use sweep_stop::{
    SweepFence, SweepState, SweepStopReason, should_stop_before_wave, sweep_stop_reason,
};
#[allow(unused_imports)]
pub use wire::{
    HardHardAgreedPlan, HardHardCoordination, HardHardOfferParameters, HardHardProbeStrategy,
    HardHardRole, HardHardV2Envelope, HardHardV2Stage, plan_digest, start_agreement,
};
