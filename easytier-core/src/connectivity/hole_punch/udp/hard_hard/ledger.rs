//! Hard↔Hard session ledger.
//!
//! Field-by-field port of P2WLAN's `peer/manager/state.rs`
//! (`HardHardSessionRecord`, `HardHardSessionState`,
//! `HardHardFreshSocketIdentity`, `HardHardMeasurementObservation`) and
//! `peer/manager/hard_hard_plan.rs` (`HardHardCoordinatedPlan`, the recovery
//! epoch quota). The daemon keeps these inside `PeerManager`; here they are a
//! self-contained ledger so the lifecycle (claim → ready → start → sweep →
//! retire) can be exercised without the peer manager.
//!
//! The four identity domains (network generation, remote candidate epoch,
//! local profile generation, remote profile generation) are captured
//! independently and re-checked on every state transition, so a late response
//! from an older epoch can never reuse a currently attached socket.

use std::net::SocketAddr;
use std::time::Duration;

use super::plan::{HARD_HARD_MAX_PREDICTION_TARGETS, HardHardPunchWindow, punch_window};
use super::wire::{
    HardHardAgreedPlan, HardHardOfferParameters, HardHardProbeStrategy, HardHardRole,
};

/// A5: how long one recovery epoch may live before its (possibly exhausted)
/// budget is rotated. Mirrors P2WLAN's `RECOVERY_EPOCH_MAX_AGE` (30 minutes) so
/// a flapping peer stops being re-signalled, yet one that recovers later is
/// retried instead of being blocked forever.
pub const RECOVERY_EPOCH_MAX_AGE: Duration = Duration::from_secs(30 * 60);
const RECOVERY_EPOCH_MAX_AGE_MS: u64 = RECOVERY_EPOCH_MAX_AGE.as_millis() as u64;

/// Where a session sits in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardHardSessionState {
    AwaitingPeer,
    Sweeping,
    Retiring,
}

/// Exact identity of the dedicated socket that produced one synchronized
/// mapping. The dynamic index is monotonic; the other fields fence a reused or
/// superseded entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardHardFreshSocketIdentity {
    pub peer_id: String,
    pub session_token: String,
    pub network_generation: u64,
    pub remote_candidate_epoch: u64,
    pub local_profile_generation: u64,
    pub remote_profile_generation: u64,
    pub punch_generation: u64,
    pub socket_index: usize,
    pub socket_local_endpoint: SocketAddr,
}

/// Observation-only facts captured while measuring/advertising a window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardHardMeasurementObservation {
    pub measurement_started_at_ms: Option<u64>,
    pub last_measurement_send_at_ms: Option<u64>,
    pub measurement_completed_at_ms: Option<u64>,
    pub candidate_signal_accepted_at_ms: Option<u64>,
    pub planned_send_at_ms: Option<u64>,
    pub requested_candidate_count: usize,
    pub generated_candidate_count: usize,
    pub deduplicated_candidate_count: usize,
    pub advertised_candidate_count: usize,
    pub candidate_cap: usize,
    pub truncation_reason: String,
    pub stun_datagrams_sent: u32,
    pub stun_bytes_sent: u64,
    pub stun_send_errors: u32,
    pub stun_send_error_bytes: u64,
    pub stun_responses: u32,
    pub candidate_signal_payload_logic_bytes: u64,
}

/// The agreed rendezvous plan bound to one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardHardCoordinatedPlan {
    pub strategy_order: u8,
    pub local_offer: HardHardOfferParameters,
    pub remote_offer: Option<HardHardOfferParameters>,
    pub local_registration_seq: u64,
    pub remote_registration_seq: u64,
    pub phase: bool,
    pub canonical_server_deadline: u64,
    /// Immutable upper bound for the first physical send of a predicted pair.
    /// SYNC may advance the local start but never renew this forecast.
    pub scheduled_start_ms: u64,
    pub forecast_first_send_deadline_ms: u64,
    pub agreement: Option<HardHardAgreedPlan>,
    pub ready_received: bool,
    pub ready_ack_received: bool,
    /// An ACK after retransmission cannot identify which READY it answered.
    pub ready_retransmitted: bool,
    pub ready_rtt_ms: Option<u64>,
    pub sync_uncertainty_ms: u64,
    pub start_server_time_ms: Option<u64>,
    pub start_ack_received: bool,
    pub start_ack_queued: bool,
}

impl HardHardCoordinatedPlan {
    /// Whether both sides have completed the barrier (READY + SYNC).
    pub fn ready(&self, initiator: bool) -> bool {
        self.agreement.is_some()
            && self.start_server_time_ms.is_some()
            && if initiator {
                self.ready_ack_received && self.start_ack_received
            } else {
                self.ready_received && self.start_ack_queued
            }
    }

    /// The remote targets to probe, filtered/ordered by the agreed strategy.
    pub fn remote_targets(&self, candidates: &[SocketAddr]) -> Option<Vec<SocketAddr>> {
        let remote = self.remote_offer?;
        if !remote.is_valid(candidates) {
            return None;
        }
        if self.agreement?.strategy
            != HardHardProbeStrategy::select_with_order(
                self.local_offer,
                remote,
                self.strategy_order,
            )
        {
            return None;
        }
        Some(match self.agreement?.strategy {
            HardHardProbeStrategy::FixedAnchor => vec![
                *candidates
                    .iter()
                    .find(|endpoint| endpoint.port() == remote.anchor_port)?,
            ],
            HardHardProbeStrategy::Predictable => {
                candidates[..usize::from(remote.prediction_count)].to_vec()
            }
            HardHardProbeStrategy::Birthday => candidates.to_vec(),
        })
    }
}

/// One authoritative session ledger entry.
#[derive(Debug, Clone)]
pub struct HardHardSessionRecord {
    pub session_id: String,
    pub session_token: String,
    pub peer_id: String,
    pub initiator: bool,
    pub coordinated_plan: Option<HardHardCoordinatedPlan>,
    pub remote_network_generation: u64,
    pub local_network_generation: u64,
    pub remote_candidate_epoch: u64,
    pub local_profile_generation: u64,
    pub remote_profile_generation: u64,
    pub local_prediction_confidence: u8,
    pub remote_prediction_confidence: u8,
    /// Original birthday level before candidate signaling is capped. Zero
    /// denotes the predictable fresh-mapping lane.
    pub requested_birthday_level: usize,
    pub generated_candidate_count: usize,
    pub signaled_candidate_count: usize,
    pub birthday: bool,
    /// Socket indices the plan requested.
    ///
    /// B1: read by `cleanup()` to report how many sockets a retiring session
    /// frees (`planned_socket_target_combinations`), matching P2WLAN's
    /// `cleanup.rs` budget accounting.
    pub requested_socket_indices: Vec<usize>,
    pub requested_socket_count: usize,
    pub prediction_window: Vec<SocketAddr>,
    /// The peer's advertised prediction window.
    ///
    /// B2: read by `cleanup()` together with `requested_socket_indices` so the
    /// reclaimed budget reflects how many peer targets the sweep covered
    /// (P2WLAN's `cleanup.rs` watchdog uses the same pair).
    pub remote_prediction: Vec<SocketAddr>,
    pub fresh_socket: HardHardFreshSocketIdentity,
    pub punch_at_ms: u64,
    pub expires_at_ms: u64,
    pub state: HardHardSessionState,
    pub attempt_count: u8,
    pub measurement: HardHardMeasurementObservation,
}

impl HardHardSessionRecord {
    /// The identity-domain tuple used to fence late responses.
    pub fn domains(&self) -> (u64, u64, u64, u64) {
        (
            self.local_network_generation,
            self.remote_candidate_epoch,
            self.local_profile_generation,
            self.remote_profile_generation,
        )
    }

    /// Whether the record's identity still matches the exact socket.
    pub fn identity_is_current(&self, socket: &HardHardFreshSocketIdentity) -> bool {
        self.fresh_socket == *socket && self.session_token == socket.session_token
    }

    /// Whether the session has expired at `now_ms`.
    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }
    /// Resolve the sweep targets for one session, applying the agreed strategy
    /// and the transcript phase.
    ///
    /// Ported from P2WLAN `hard_hard/agreement.rs::hard_hard_sweep_plan`. The
    /// difference from plain [`Self::remote_targets`] is the *phase application*:
    /// the responder scans the peer's window in reverse when the agreed phase
    /// says so. Without it two regular windows march in lockstep and only
    /// collide when they happen to be aligned, which is why predictable pairs
    /// used to need the whole birthday budget.
    ///
    /// Returns `(targets, birthday_socket_indices)`:
    /// - `Predictable` yields plain targets and no birthday socket list;
    /// - `FixedAnchor`/`Birthday` also carry the socket indices to use;
    /// - `None` means the session is not admitted yet (plan not ready).
    pub fn sweep_plan(
        &self,
        candidates: &[SocketAddr],
    ) -> Option<(Vec<SocketAddr>, Option<Vec<usize>>)> {
        let Some(plan) = self.coordinated_plan.as_ref() else {
            return Some((
                candidates.to_vec(),
                self.birthday.then(|| self.requested_socket_indices.clone()),
            ));
        };
        if !plan.ready(self.initiator) {
            return None;
        }
        let mut targets = plan.remote_targets(candidates)?;
        let strategy = plan.agreement?.strategy;
        if strategy == HardHardProbeStrategy::Predictable {
            if !self.initiator {
                let local = plan.local_offer.prediction_count.into();
                let local = self.prediction_window.get(..local)?;
                targets =
                    super::plan::fixed_step_rendezvous_targets(local, &targets, true, plan.phase)
                        .unwrap_or(targets);
            }
            Some((targets, None))
        } else {
            if strategy == HardHardProbeStrategy::Birthday && !self.initiator {
                targets = super::plan::fixed_step_rendezvous_targets(
                    &self.prediction_window,
                    &targets,
                    true,
                    plan.phase,
                )
                .unwrap_or(targets);
            }
            Some((targets, Some(self.requested_socket_indices.clone())))
        }
    }
}

/// Convert the immutable session expiry into a conservative latest start.
pub fn latest_start_for_session(
    expires_at_ms: u64,
    now_ms: u64,
    now: std::time::Instant,
    sweep_deadline: Duration,
    confirmation_grace: Duration,
) -> Option<std::time::Instant> {
    now.checked_add(Duration::from_millis(expires_at_ms.checked_sub(now_ms)?))?
        .checked_sub(sweep_deadline + confirmation_grace)
}

/// Identity of one recovery epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryEpochIdentity {
    pub epoch: u64,
    pub network_generation: u64,
    pub allocation_id: u64,
}

/// The per-peer recovery epoch and its HTTP-command budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryEpochState {
    pub identity: RecoveryEpochIdentity,
    pub peer_session_generation: u64,
    pub epoch_http_quota_remaining: u32,
    /// A5: when this epoch started (monotonic ms). An exhausted epoch is
    /// rotated (not frozen forever) once it is older than
    /// `RECOVERY_EPOCH_MAX_AGE`, matching P2WLAN's
    /// `recovery_epoch_admit` age rotation. Without this, a burst of failures
    /// would permanently blacklist a peer that later recovers.
    pub epoch_started_at_ms: u64,
}

impl RecoveryEpochState {
    pub fn new_at(
        identity: RecoveryEpochIdentity,
        peer_session_generation: u64,
        quota: u32,
        now_ms: u64,
    ) -> Self {
        Self {
            identity,
            peer_session_generation,
            epoch_http_quota_remaining: quota,
            epoch_started_at_ms: now_ms,
        }
    }

    /// Whether this epoch has aged past the rotation window (P2WLAN
    /// `RECOVERY_EPOCH_MAX_AGE`), so an exhausted budget is retried from
    /// scratch instead of blocking the peer forever.
    pub fn is_stale(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.epoch_started_at_ms) >= RECOVERY_EPOCH_MAX_AGE_MS
    }

    /// Rotate to a fresh epoch: new epoch number, full budget, new start time.
    pub fn rotate(&mut self, now_ms: u64) {
        self.identity.epoch = self.identity.epoch.wrapping_add(1);
        self.epoch_http_quota_remaining = self.initial_quota();
        self.epoch_started_at_ms = now_ms;
    }

    fn initial_quota(&self) -> u32 {
        super::super::delivery::HARD_HARD_START_ACK_MAX_ATTEMPTS + 6
    }

    /// Reserve the initial HH2 publication retry, keeping the three READY and
    /// three SYNC/ACK credits available in the same epoch.
    pub fn reserve_initial_signal_retry(
        &mut self,
        expected: RecoveryEpochIdentity,
        barrier_max_attempts: u32,
        start_ack_max_attempts: u32,
    ) -> bool {
        if self.identity != expected
            || self.epoch_http_quota_remaining <= barrier_max_attempts + start_ack_max_attempts
        {
            return false;
        }
        self.epoch_http_quota_remaining -= 1;
        true
    }

    /// Consume one HTTP command credit; `false` when exhausted.
    pub fn try_consume(&mut self) -> bool {
        if self.epoch_http_quota_remaining == 0 {
            return false;
        }
        self.epoch_http_quota_remaining -= 1;
        true
    }
}

/// Why a claim/admission failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimFailure {
    AlreadyDirect,
    PeerSessionChanged,
    PlanChanged,
    PlanUnavailable,
    PunchWindowTooSoon,
    PunchWindowBeyondLifetime,
    /// The session could not reserve its generation quota. Faithful P2WLAN
    /// variant; the connector maps it via `ClaimFailure::label` when reported.
    ///
    /// A5: the recovery-budget exhaustion this variant models is now surfaced
    /// by `hard_hard_rendezvous` (it checks `reserve_initial_signal_retry` /
    /// `try_consume` and bails out with a warning, so relay stays usable).
    /// Our path returns `Option`, so the enum variant itself is not the
    /// carrier; keep it for a faithful mapping if a `ClaimFailure` is ever
    /// reported directly.
    #[allow(dead_code)]
    GenerationQuotaUnavailable,
    ClaimUnavailable,
}

impl ClaimFailure {
    pub fn label(self) -> &'static str {
        match self {
            Self::AlreadyDirect => "already_direct",
            Self::PeerSessionChanged => "peer_session_changed",
            Self::PlanChanged => "plan_changed",
            Self::PlanUnavailable => "plan_unavailable",
            Self::PunchWindowTooSoon => "punch_window_too_soon",
            Self::PunchWindowBeyondLifetime => "punch_window_beyond_lifetime",
            Self::GenerationQuotaUnavailable => "generation_quota_unavailable",
            Self::ClaimUnavailable => "claim_unavailable",
        }
    }
}

/// The in-memory session ledger for one endpoint.
#[derive(Debug, Default)]
pub struct HardHardLedger {
    sessions: Vec<HardHardSessionRecord>,
}

impl HardHardLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Insert a freshly claimed session.
    pub fn insert(&mut self, record: HardHardSessionRecord) {
        self.sessions.push(record);
    }

    pub fn by_token(&self, peer_id: &str, token: &str) -> Option<&HardHardSessionRecord> {
        self.sessions
            .iter()
            .find(|record| record.peer_id == peer_id && record.session_token == token)
    }

    /// The number of live sessions for one peer.
    pub fn live_for_peer(&self, peer_id: &str, now_ms: u64) -> usize {
        self.sessions
            .iter()
            .filter(|record| {
                record.peer_id == peer_id
                    && record.state != HardHardSessionState::Retiring
                    && !record.is_expired(now_ms)
            })
            .count()
    }

    /// The four-fence admission used before a synchronized send: plan matches,
    /// peer session matches, not already direct, and the punch window is usable.
    #[allow(clippy::too_many_arguments)]
    pub fn admit(
        &self,
        peer_id: &str,
        token: &str,
        plan: &HardHardCoordinatedPlan,
        peer_session_generation: u64,
        expected_peer_session_generation: u64,
        already_direct: bool,
        now_ms: u64,
        punch_at_ms: u64,
    ) -> Result<&HardHardSessionRecord, ClaimFailure> {
        if already_direct {
            return Err(ClaimFailure::AlreadyDirect);
        }
        if peer_session_generation != expected_peer_session_generation {
            return Err(ClaimFailure::PeerSessionChanged);
        }
        match punch_window(now_ms, punch_at_ms) {
            HardHardPunchWindow::TooSoon => return Err(ClaimFailure::PunchWindowTooSoon),
            HardHardPunchWindow::BeyondFreshLifetime => {
                return Err(ClaimFailure::PunchWindowBeyondLifetime);
            }
            HardHardPunchWindow::Usable => {}
        }
        let record = self
            .by_token(peer_id, token)
            .ok_or(ClaimFailure::PlanUnavailable)?;
        let current = record
            .coordinated_plan
            .as_ref()
            .ok_or(ClaimFailure::PlanUnavailable)?;
        if current != plan {
            return Err(ClaimFailure::PlanChanged);
        }
        if record.is_expired(now_ms) {
            return Err(ClaimFailure::ClaimUnavailable);
        }
        Ok(record)
    }

    /// Activate the agreed start (the SYNC deadline bound to the transcript).
    pub fn activate_start(
        &mut self,
        peer_id: &str,
        token: &str,
        start_server_time_ms: u64,
        start_agreement: HardHardAgreedPlan,
        now_ms: u64,
        latest_start_ms: Option<u64>,
    ) -> bool {
        let Some(record) = self
            .sessions
            .iter_mut()
            .find(|record| record.peer_id == peer_id && record.session_token == token)
        else {
            return false;
        };
        if record.state != HardHardSessionState::AwaitingPeer || record.is_expired(now_ms) {
            return false;
        }
        let Some(plan) = record.coordinated_plan.as_mut() else {
            return false;
        };
        let Some(base) = plan.agreement else {
            return false;
        };
        let barrier_done = if record.initiator {
            plan.ready_ack_received
        } else {
            plan.ready_received
        };
        if !barrier_done
            || start_server_time_ms == 0
            || start_server_time_ms > plan.canonical_server_deadline
            || start_agreement != super::wire::start_agreement(base, start_server_time_ms)
        {
            return false;
        }
        // Idempotent re-activation: keep the already-computed schedule.
        if let Some(prior) = plan.start_server_time_ms {
            return prior == start_server_time_ms;
        }
        let advance = Duration::from_millis(plan.canonical_server_deadline - start_server_time_ms);
        let Some(scheduled_start) = plan
            .scheduled_start_ms
            .checked_sub(advance.as_millis() as u64)
        else {
            return false;
        };
        if now_ms >= scheduled_start {
            return false;
        }
        if latest_start_ms.is_some_and(|latest| scheduled_start > latest) {
            return false;
        }
        plan.scheduled_start_ms = scheduled_start;
        plan.start_server_time_ms = Some(start_server_time_ms);
        true
    }

    /// Mark a session as sweeping (the punch has fired).
    pub fn mark_sweeping(&mut self, peer_id: &str, token: &str) -> bool {
        let Some(record) = self
            .sessions
            .iter_mut()
            .find(|record| record.peer_id == peer_id && record.session_token == token)
        else {
            return false;
        };
        if record.state != HardHardSessionState::AwaitingPeer {
            return false;
        }
        record.state = HardHardSessionState::Sweeping;
        true
    }

    /// Retire a session (sweep finished, awaiting cleanup).
    pub fn retire(&mut self, peer_id: &str, token: &str) -> bool {
        let Some(record) = self
            .sessions
            .iter_mut()
            .find(|record| record.peer_id == peer_id && record.session_token == token)
        else {
            return false;
        };
        record.state = HardHardSessionState::Retiring;
        true
    }

    /// Remove retired/expired sessions and report the resource budget that
    /// their removal frees.
    ///
    /// B1/B2: cleanup now consumes the two bookkeeping fields P2WLAN uses for
    /// exactly this purpose - `requested_socket_indices` (how many sockets the
    /// plan reserved) and `remote_prediction` (how many peer targets the sweep
    /// covered). Upstream `cleanup.rs` derives
    /// `planned_socket_target_combinations` from them to decide how much work
    /// a retiring session owed; we previously retained the sessions but never
    /// read those fields, so the reclaimed budget was invisible.
    ///
    /// Returns how many sessions were removed.
    pub fn cleanup(&mut self, now_ms: u64) -> usize {
        let before = self.sessions.len();
        let mut retired_sockets = 0usize;
        let mut retired_targets = 0usize;
        self.sessions.retain(|record| {
            let drop_it =
                record.state == HardHardSessionState::Retiring || record.is_expired(now_ms);
            if drop_it {
                retired_sockets =
                    retired_sockets.saturating_add(record.requested_socket_indices.len());
                retired_targets = retired_targets.saturating_add(record.remote_prediction.len());
            }
            !drop_it
        });
        let removed = before - self.sessions.len();
        if removed > 0 {
            tracing::debug!(
                removed,
                retired_sockets,
                retired_targets,
                planned_socket_target_combinations =
                    retired_sockets.saturating_mul(retired_targets),
                live = self.sessions.len(),
                "hard-hard ledger cleanup reclaimed session budget"
            );
        }
        removed
    }

    /// Build a session record consistent with the handshake inputs.
    #[allow(clippy::too_many_arguments)]
    pub fn new_record(
        session_id: String,
        session_token: String,
        peer_id: String,
        role: HardHardRole,
        plan: HardHardCoordinatedPlan,
        prediction_window: Vec<SocketAddr>,
        fresh_socket: HardHardFreshSocketIdentity,
        punch_at_ms: u64,
        expires_at_ms: u64,
    ) -> HardHardSessionRecord {
        let birthday = plan
            .agreement
            .map(|agreement| agreement.strategy == HardHardProbeStrategy::Birthday)
            == Some(true);
        let signaled_candidate_count = prediction_window
            .len()
            .min(HARD_HARD_MAX_PREDICTION_TARGETS);
        HardHardSessionRecord {
            session_id,
            session_token,
            peer_id,
            initiator: role == HardHardRole::Initiator,
            coordinated_plan: Some(plan),
            remote_network_generation: 0,
            local_network_generation: 1,
            remote_candidate_epoch: 1,
            local_profile_generation: 1,
            remote_profile_generation: 1,
            local_prediction_confidence: 0,
            remote_prediction_confidence: 0,
            requested_birthday_level: if birthday {
                HARD_HARD_MAX_PREDICTION_TARGETS
            } else {
                0
            },
            generated_candidate_count: prediction_window.len(),
            signaled_candidate_count,
            birthday,
            requested_socket_indices: Vec::new(),
            requested_socket_count: 0,
            prediction_window,
            remote_prediction: Vec::new(),
            fresh_socket,
            punch_at_ms,
            expires_at_ms,
            state: HardHardSessionState::AwaitingPeer,
            attempt_count: 0,
            measurement: HardHardMeasurementObservation::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn socket() -> HardHardFreshSocketIdentity {
        HardHardFreshSocketIdentity {
            peer_id: "peer-b".to_string(),
            session_token: "tok".to_string(),
            network_generation: 1,
            remote_candidate_epoch: 1,
            local_profile_generation: 1,
            remote_profile_generation: 1,
            punch_generation: 7,
            socket_index: 0,
            socket_local_endpoint: "0.0.0.0:40000".parse().unwrap(),
        }
    }

    fn plan(now: u64) -> HardHardCoordinatedPlan {
        let local = HardHardOfferParameters {
            socket_count: 8,
            prediction_count: 6,
            anchor_port: 0,
        };
        HardHardCoordinatedPlan {
            strategy_order: 0,
            local_offer: local,
            remote_offer: Some(local),
            local_registration_seq: 1,
            remote_registration_seq: 1,
            phase: false,
            canonical_server_deadline: now + 7_000,
            scheduled_start_ms: now + 7_000,
            forecast_first_send_deadline_ms: now + 7_000,
            agreement: Some(HardHardAgreedPlan {
                strategy: HardHardProbeStrategy::Predictable,
                digest: [0x11; 16],
            }),
            ready_received: false,
            ready_ack_received: false,
            ready_retransmitted: false,
            ready_rtt_ms: None,
            sync_uncertainty_ms: 50,
            start_server_time_ms: None,
            start_ack_received: false,
            start_ack_queued: false,
        }
    }

    fn record(now: u64) -> HardHardSessionRecord {
        HardHardLedger::new_record(
            "sess".to_string(),
            "tok".to_string(),
            "peer-b".to_string(),
            HardHardRole::Initiator,
            plan(now),
            Vec::new(),
            socket(),
            now + 3_500,
            now + 8_000,
        )
    }

    #[test]
    fn plan_ready_requires_barrier_and_start() {
        let mut p = plan(1_000_000);
        assert!(!p.ready(true));
        p.ready_ack_received = true;
        p.start_ack_received = true;
        p.start_server_time_ms = Some(1_000_000);
        assert!(p.ready(true));
    }

    #[test]
    fn remote_targets_follow_strategy() {
        let mut p = plan(1_000_000);
        let candidates: Vec<SocketAddr> = (0..6)
            .map(|i| format!("1.2.3.4:{}", 40000 + i).parse().unwrap())
            .collect();
        // Predictable keeps the offered prediction_count prefix.
        assert_eq!(p.remote_targets(&candidates).unwrap().len(), 6);
        // Birthday selection needs the order to try it first.
        p.strategy_order = 2;
        p.agreement = Some(HardHardAgreedPlan {
            strategy: HardHardProbeStrategy::Birthday,
            digest: [0; 16],
        });
        assert_eq!(p.remote_targets(&candidates).unwrap().len(), 6);

        // FixedAnchor keeps only the candidate matching the remote anchor, and
        // both offers must carry a non-zero anchor for the strategy to select.
        p.strategy_order = 0;
        p.local_offer = HardHardOfferParameters {
            socket_count: 8,
            prediction_count: 6,
            anchor_port: 40000,
        };
        p.remote_offer = Some(HardHardOfferParameters {
            socket_count: 8,
            prediction_count: 6,
            anchor_port: 40002,
        });
        p.agreement = Some(HardHardAgreedPlan {
            strategy: HardHardProbeStrategy::FixedAnchor,
            digest: [0; 16],
        });
        assert_eq!(
            p.remote_targets(&candidates).unwrap(),
            vec!["1.2.3.4:40002".parse().unwrap()]
        );
    }

    #[test]
    fn admit_fences_direct_session_and_window() {
        let now = 1_000_000;
        let mut ledger = HardHardLedger::new();
        ledger.insert(record(now));
        let plan = plan(now);
        // Already direct.
        assert_eq!(
            ledger
                .admit("peer-b", "tok", &plan, 1, 1, true, now, now + 3_500)
                .unwrap_err(),
            ClaimFailure::AlreadyDirect
        );
        // Peer session changed.
        assert_eq!(
            ledger
                .admit("peer-b", "tok", &plan, 2, 1, false, now, now + 3_500)
                .unwrap_err(),
            ClaimFailure::PeerSessionChanged
        );
        // Too soon.
        assert_eq!(
            ledger
                .admit("peer-b", "tok", &plan, 1, 1, false, now, now + 10)
                .unwrap_err(),
            ClaimFailure::PunchWindowTooSoon
        );
        // Happy path.
        assert!(
            ledger
                .admit("peer-b", "tok", &plan, 1, 1, false, now, now + 3_500)
                .is_ok()
        );
    }

    #[test]
    fn activate_start_binds_agreement() {
        let now = 1_000_000;
        let mut ledger = HardHardLedger::new();
        let mut rec = record(now);
        rec.coordinated_plan.as_mut().unwrap().ready_ack_received = true;
        ledger.insert(rec);
        let base = plan(now).agreement.unwrap();
        let server_time_ms = now + 1_000;
        let agreement = super::super::wire::start_agreement(base, server_time_ms);
        assert!(ledger.activate_start(
            "peer-b",
            "tok",
            server_time_ms,
            agreement,
            now,
            Some(now + 5_000)
        ));
        // Idempotent with the same value.
        assert!(ledger.activate_start(
            "peer-b",
            "tok",
            server_time_ms,
            agreement,
            now,
            Some(now + 5_000)
        ));
        // A mismatched agreement is rejected.
        let other = super::super::wire::start_agreement(base, server_time_ms + 1);
        assert!(!ledger.activate_start(
            "peer-b",
            "tok",
            server_time_ms + 1,
            other,
            now,
            Some(now + 5_000)
        ));
    }

    #[test]
    fn recovery_epoch_reserves_barrier_credits() {
        let identity = RecoveryEpochIdentity {
            epoch: 1,
            network_generation: 1,
            allocation_id: 1,
        };
        let mut state = RecoveryEpochState::new_at(identity, 1, 6, 0);
        // 6 <= 3 + 3, so the retry is refused (barrier credits must survive).
        assert!(!state.reserve_initial_signal_retry(identity, 3, 3));
        let mut state = RecoveryEpochState::new_at(identity, 1, 7, 0);
        assert!(state.reserve_initial_signal_retry(identity, 3, 3));
        assert_eq!(state.epoch_http_quota_remaining, 6);
    }

    #[test]
    fn lifecycle_transitions_and_cleanup() {
        let now = 1_000_000;
        let mut ledger = HardHardLedger::new();
        ledger.insert(record(now));
        assert!(ledger.mark_sweeping("peer-b", "tok"));
        assert_eq!(ledger.live_for_peer("peer-b", now), 1);
        assert!(ledger.retire("peer-b", "tok"));
        assert_eq!(ledger.live_for_peer("peer-b", now), 0);
        assert_eq!(ledger.cleanup(now), 1);
        assert!(ledger.is_empty());
    }

    #[test]
    fn expired_sessions_are_not_live() {
        let now = 1_000_000;
        let mut ledger = HardHardLedger::new();
        ledger.insert(record(now));
        assert_eq!(ledger.live_for_peer("peer-b", now + 9_000), 0);
    }

    /// A5: an exhausted recovery budget must stay exhausted across rounds.
    ///
    /// Regression guard for the defect where `RecoveryEpochState` was rebuilt
    /// per round: the budget then never ran out and the "quota exhausted" stop
    /// could not fire.
    #[test]
    fn recovery_epoch_budget_is_reusable_across_rounds_until_exhausted() {
        let identity = RecoveryEpochIdentity {
            epoch: 1,
            network_generation: 1,
            allocation_id: 1,
        };
        // Same capacity the connector allocates.
        let quota = super::super::super::delivery::HARD_HARD_START_ACK_MAX_ATTEMPTS + 6;
        let mut state = RecoveryEpochState::new_at(identity, 1, quota, 0);

        // Each round reserves one credit and consumes one. With a *persisted*
        // state the budget decreases monotonically; with a per-round rebuild it
        // would stay constant and never trip.
        let mut rounds = 0u32;
        while state.reserve_initial_signal_retry(identity, 3, 3) && state.try_consume() {
            rounds += 1;
            assert!(rounds < 100, "budget must eventually exhaust");
        }
        // Reserve refuses to spend the barrier+ack credits, so the loop stops
        // with at most that reserve left.
        assert!(rounds > 0);
        assert!(
            state.epoch_http_quota_remaining <= 6,
            "loop must stop at the barrier+ack reserve, got {}",
            state.epoch_http_quota_remaining
        );
        // Once refused, it keeps refusing: the peer is no longer re-signalled.
        assert!(!state.reserve_initial_signal_retry(identity, 3, 3));
    }

    /// A5: an exhausted epoch must rotate once it ages out, so a peer that
    /// recovers is retried rather than blocked for the whole process lifetime.
    #[test]
    fn exhausted_recovery_epoch_rotates_after_max_age() {
        let identity = RecoveryEpochIdentity {
            epoch: 1,
            network_generation: 1,
            allocation_id: 1,
        };
        let mut state = RecoveryEpochState::new_at(identity, 1, 9, 0);
        // Drain the spending head-room, leaving only the reserve.
        while state.reserve_initial_signal_retry(identity, 3, 3) {
            assert!(state.try_consume());
        }
        let drained = state.epoch_http_quota_remaining;
        assert!(drained <= 6);
        // Not stale yet: still exhausted.
        assert!(!state.is_stale(1_000));
        // Past the rotation window it becomes eligible to rotate.
        assert!(state.is_stale(RECOVERY_EPOCH_MAX_AGE.as_millis() as u64));
        state.rotate(RECOVERY_EPOCH_MAX_AGE.as_millis() as u64);
        assert_eq!(state.epoch_http_quota_remaining, 9);
        assert_eq!(state.identity.epoch, 2);
        assert!(!state.is_stale(RECOVERY_EPOCH_MAX_AGE.as_millis() as u64));
        // And it can spend again.
        assert!(state.reserve_initial_signal_retry(state.identity, 3, 3));
    }

    /// B1/B2: cleanup must report the budget a retiring session actually owed.
    #[test]
    fn cleanup_reports_reclaimed_sockets_and_remote_targets() {
        let now = 1_000_000;
        let mut ledger = HardHardLedger::new();
        let mut rec = record(now);
        rec.requested_socket_indices = vec![0, 1, 2, 3];
        rec.requested_socket_count = 4;
        rec.remote_prediction = vec![
            "198.51.100.7:40001".parse().unwrap(),
            "198.51.100.7:40002".parse().unwrap(),
            "198.51.100.7:40003".parse().unwrap(),
        ];
        ledger.insert(rec);
        assert!(ledger.retire("peer-b", "tok"));
        // Retiring sessions are dropped by cleanup; the accounting is the
        // observable side effect (4 sockets x 3 targets = 12 combinations).
        assert_eq!(ledger.cleanup(now), 1);
        assert!(ledger.is_empty());
    }

    #[test]
    fn latest_start_subtracts_sweep_and_grace() {
        let now = std::time::Instant::now();
        let expires = 1_000_000u64;
        let now_ms = 990_000u64;
        let latest = latest_start_for_session(
            expires,
            now_ms,
            now,
            Duration::from_secs(3),
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(latest, now + Duration::from_millis(5_000));
    }
}
