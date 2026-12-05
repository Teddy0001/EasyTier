//! Global punch-session deduplication table.
//!
//! Field-by-field port of P2WLAN's `lib/punch_dedup.rs`. This is the
//! authoritative per-endpoint table that stops two punch attempts for the same
//! peer from overlapping, and gives priority/epoch/generation preemption plus a
//! short first-send protection so a candidate refresh cannot erase a rendezvous
//! that has already reached its first-send edge.
//!
//! The daemon guards it with `Arc<std::sync::Mutex<..>>` and consults
//! `PeerManager` for the lifecycle fences; here the lifecycle inputs
//! (`peer_session_generation`, `network_generation`, recovery `epoch`, fresh
//! prediction generation) are plain values supplied by the caller.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::hard_hard::worker::SessionCancellation;
use super::rendezvous::RELAY_ASSISTED_PUNCH_LEAD;

/// Background retry / birthday sweep sessions. Never preempts anything.
pub const PUNCH_PRIORITY_BACKGROUND: u8 = 0;
/// Ordinary synchronized punch (candidate refresh, handshake offers).
pub const PUNCH_PRIORITY_SYNCHRONIZED: u8 = 1;
/// Synchronized punch triggered by a fresh-mapping prediction.
pub const PUNCH_PRIORITY_FRESH_PREDICTION: u8 = 2;
/// A bilateral measured rendezvous (Hard↔Hard).
pub const PUNCH_PRIORITY_HARD_HARD: u8 = 3;

/// Why a cancelled permit was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PunchCancellationReason {
    PeerLifecycle,
    NetworkGenerationChanged,
    RecoveryEpochChanged,
    SynchronizedPreemptedBackground,
    FreshPredictionPreempted,
}

impl PunchCancellationReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::PeerLifecycle => "peer_lifecycle",
            Self::NetworkGenerationChanged => "network_generation_changed",
            Self::RecoveryEpochChanged => "recovery_epoch_changed",
            Self::SynchronizedPreemptedBackground => "synchronized_preempted_background",
            Self::FreshPredictionPreempted => "fresh_prediction_preempted",
        }
    }
}

/// Why a new trigger was deliberately folded into the active punch plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PunchClaimDeferredReason {
    SameEpochActive,
    CancelledOwnerCleanup,
    LowerPriorityActive,
    SameOrOlderFreshPrediction,
    RendezvousLeadProtected,
    FirstSendProtected,
}

impl PunchClaimDeferredReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::SameEpochActive => "same_epoch_active_session",
            Self::CancelledOwnerCleanup => "cancelled_owner_cleanup_pending",
            Self::LowerPriorityActive => "higher_priority_active_session",
            Self::SameOrOlderFreshPrediction => "same_or_older_fresh_prediction",
            Self::RendezvousLeadProtected => "active_rendezvous_lead_protected",
            Self::FirstSendProtected => "active_first_send_protected",
        }
    }
}

/// Details of an incoming trigger merged into an active plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeferredPunchClaim {
    pub active_session_id: u64,
    pub active_epoch: u64,
    pub active_network_generation: u64,
    pub active_punch_at_ms: Option<u64>,
    pub reason: PunchClaimDeferredReason,
}

/// Result of claiming a relay-coordinated synchronized punch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RendezvousPunchClaim {
    Claimed(PunchSessionPermit),
    Deferred(DeferredPunchClaim),
    /// The caller belongs to a lifecycle which was already retired, or is older
    /// than the active replacement owner.
    RejectedStalePeerSession,
}

struct PunchAttemptRecord {
    session_id: u64,
    peer_session_generation: u64,
    priority: u8,
    epoch: u64,
    fresh_generation: Option<u64>,
    network_generation: u64,
    punch_at_ms: Option<u64>,
    first_send_started_at_ms: Option<u64>,
    owner_count: usize,
    cancellation: Arc<SessionCancellation>,
}

impl PunchAttemptRecord {
    fn first_send_is_protected(&self, now_ms: u64) -> bool {
        let guard_ms = RELAY_ASSISTED_PUNCH_LEAD.as_millis() as u64;
        if let Some(first_send_started_at_ms) = self.first_send_started_at_ms {
            return now_ms.saturating_sub(first_send_started_at_ms) <= guard_ms;
        }
        let Some(punch_at_ms) = self.punch_at_ms else {
            return false;
        };
        let lead_start = punch_at_ms.saturating_sub(guard_ms);
        let lead_end = punch_at_ms.saturating_add(guard_ms);
        (lead_start..=lead_end).contains(&now_ms)
    }
}

#[derive(Default)]
struct PunchAttemptState {
    next_session_id: u64,
    active: HashMap<String, PunchAttemptRecord>,
    /// Highest peer lifecycle which crossed an authoritative cleanup boundary.
    retired_peer_sessions: HashMap<String, u64>,
}

/// One owned punch session permit. Dropping it releases one owner reference.
#[derive(Clone)]
pub struct PunchSessionPermit {
    owner: PunchAttemptDeduplicator,
    peer_id: String,
    session_id: u64,
    cancellation: Arc<SessionCancellation>,
}

impl std::fmt::Debug for PunchSessionPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PunchSessionPermit")
            .field("peer_id", &self.peer_id)
            .field("session_id", &self.session_id)
            .finish()
    }
}

impl PartialEq for PunchSessionPermit {
    fn eq(&self, other: &Self) -> bool {
        self.peer_id == other.peer_id && self.session_id == other.session_id
    }
}
impl Eq for PunchSessionPermit {}

impl PunchSessionPermit {
    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    pub fn cancellation(&self) -> Arc<SessionCancellation> {
        self.cancellation.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    /// Mark the first owned UDP send dispatch (deliberately synchronous).
    pub fn mark_first_send_started(&self, now_ms: u64) -> u64 {
        self.owner
            .mark_first_send_started(&self.peer_id, self.session_id, now_ms)
    }

    /// Keep the exact dedup record owned after the worker releases its permit.
    pub fn clone_for_cleanup(&self) -> Self {
        self.owner.retain(&self.peer_id, self.session_id);
        Self {
            owner: self.owner.clone(),
            peer_id: self.peer_id.clone(),
            session_id: self.session_id,
            cancellation: self.cancellation.clone(),
        }
    }
}

impl Drop for PunchSessionPermit {
    fn drop(&mut self) {
        self.owner.release(&self.peer_id, self.session_id);
    }
}

/// The authoritative per-endpoint active-session table.
#[derive(Clone, Default)]
pub struct PunchAttemptDeduplicator {
    state: Arc<Mutex<PunchAttemptState>>,
}

impl std::fmt::Debug for PunchAttemptDeduplicator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PunchAttemptDeduplicator")
            .field("active", &self.active_session_count())
            .finish()
    }
}

impl PunchAttemptDeduplicator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_session_count(&self) -> usize {
        self.lock().active.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PunchAttemptState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Claim a relay-coordinated punch session with the complete plan identity.
    #[allow(clippy::too_many_arguments)]
    pub fn claim_with_rendezvous(
        &self,
        peer_id: &str,
        peer_session_generation: u64,
        network_generation: u64,
        epoch: u64,
        priority: u8,
        fresh_generation: Option<u64>,
        punch_at_ms: Option<u64>,
        now_ms: u64,
    ) -> RendezvousPunchClaim {
        let mut state = self.lock();
        if state
            .retired_peer_sessions
            .get(peer_id)
            .is_some_and(|retired| peer_session_generation <= *retired)
        {
            return RendezvousPunchClaim::RejectedStalePeerSession;
        }
        if let Some(active) = state.active.get(peer_id) {
            if peer_session_generation < active.peer_session_generation {
                return RendezvousPunchClaim::RejectedStalePeerSession;
            }
            let lifecycle_preempts = peer_session_generation > active.peer_session_generation;
            let generation_preempts = active.network_generation != 0
                && network_generation != 0
                && active.network_generation != network_generation;
            let epoch_preempts = active.epoch != 0 && epoch != 0 && active.epoch != epoch;
            let priority_preempts = active.priority < priority;
            let newer_fresh_preempts = active.priority == priority
                && priority == PUNCH_PRIORITY_FRESH_PREDICTION
                && active
                    .fresh_generation
                    .is_some_and(|active_id| fresh_generation.is_some_and(|id| id > active_id));
            let preempt = lifecycle_preempts
                || generation_preempts
                || epoch_preempts
                || priority_preempts
                || newer_fresh_preempts;
            if !preempt {
                let reason = if priority == PUNCH_PRIORITY_HARD_HARD
                    && active.priority == PUNCH_PRIORITY_HARD_HARD
                    && active.cancellation.is_cancelled()
                {
                    PunchClaimDeferredReason::CancelledOwnerCleanup
                } else if priority < active.priority {
                    PunchClaimDeferredReason::LowerPriorityActive
                } else if priority == PUNCH_PRIORITY_FRESH_PREDICTION {
                    PunchClaimDeferredReason::SameOrOlderFreshPrediction
                } else {
                    PunchClaimDeferredReason::SameEpochActive
                };
                return RendezvousPunchClaim::Deferred(DeferredPunchClaim {
                    active_session_id: active.session_id,
                    active_epoch: active.epoch,
                    active_network_generation: active.network_generation,
                    active_punch_at_ms: active.punch_at_ms,
                    reason,
                });
            }

            // Candidate refresh / newer fresh prediction cannot erase a
            // same-generation rendezvous past its lead or first-send edge.
            if !lifecycle_preempts && !generation_preempts && active.first_send_is_protected(now_ms)
            {
                let reason = if active.first_send_started_at_ms.is_some() {
                    PunchClaimDeferredReason::FirstSendProtected
                } else {
                    PunchClaimDeferredReason::RendezvousLeadProtected
                };
                return RendezvousPunchClaim::Deferred(DeferredPunchClaim {
                    active_session_id: active.session_id,
                    active_epoch: active.epoch,
                    active_network_generation: active.network_generation,
                    active_punch_at_ms: active.punch_at_ms,
                    reason,
                });
            }

            let reason = if lifecycle_preempts {
                PunchCancellationReason::PeerLifecycle
            } else if generation_preempts {
                PunchCancellationReason::NetworkGenerationChanged
            } else if epoch_preempts {
                PunchCancellationReason::RecoveryEpochChanged
            } else if priority >= PUNCH_PRIORITY_FRESH_PREDICTION {
                PunchCancellationReason::FreshPredictionPreempted
            } else {
                PunchCancellationReason::SynchronizedPreemptedBackground
            };
            let _ = reason; // recorded by the cancelled owner's worker, if any
            active.cancellation.cancel();
        }

        state.next_session_id = state.next_session_id.wrapping_add(1).max(1);
        let session_id = state.next_session_id;
        let cancellation = SessionCancellation::new();
        state.active.insert(
            peer_id.to_string(),
            PunchAttemptRecord {
                session_id,
                peer_session_generation,
                priority,
                epoch,
                fresh_generation,
                network_generation,
                punch_at_ms,
                first_send_started_at_ms: None,
                owner_count: 1,
                cancellation: cancellation.clone(),
            },
        );
        RendezvousPunchClaim::Claimed(PunchSessionPermit {
            owner: self.clone(),
            peer_id: peer_id.to_string(),
            session_id,
            cancellation,
        })
    }

    /// Convenience: claim and drop the deferred reason, returning the permit.
    ///
    /// The connector claims through [`claim_with_rendezvous`], which returns the
    /// deferred reason; this variant is kept as a faithful port for callers that
    /// do not need it.
    ///
    /// Non-algorithm: the connector uses `claim_with_rendezvous`; this sibling
    /// overload is governance/② layer.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn claim(
        &self,
        peer_id: &str,
        peer_session_generation: u64,
        network_generation: u64,
        epoch: u64,
        priority: u8,
        punch_at_ms: Option<u64>,
        now_ms: u64,
    ) -> Option<PunchSessionPermit> {
        match self.claim_with_rendezvous(
            peer_id,
            peer_session_generation,
            network_generation,
            epoch,
            priority,
            None,
            punch_at_ms,
            now_ms,
        ) {
            RendezvousPunchClaim::Claimed(permit) => Some(permit),
            RendezvousPunchClaim::Deferred(_) | RendezvousPunchClaim::RejectedStalePeerSession => {
                None
            }
        }
    }

    fn mark_first_send_started(&self, peer_id: &str, session_id: u64, now_ms: u64) -> u64 {
        let mut state = self.lock();
        if let Some(active) = state.active.get_mut(peer_id)
            && active.session_id == session_id
        {
            return *active.first_send_started_at_ms.get_or_insert(now_ms);
        }
        now_ms
    }

    fn release(&self, peer_id: &str, session_id: u64) {
        let mut state = self.lock();
        if state
            .active
            .get(peer_id)
            .is_some_and(|active| active.session_id == session_id)
        {
            let remove = state
                .active
                .get_mut(peer_id)
                .map(|active| {
                    active.owner_count = active.owner_count.saturating_sub(1);
                    active.owner_count == 0
                })
                .unwrap_or(false);
            if remove {
                state.active.remove(peer_id);
            }
        }
    }

    fn retain(&self, peer_id: &str, session_id: u64) {
        let mut state = self.lock();
        if let Some(active) = state
            .active
            .get_mut(peer_id)
            .filter(|active| active.session_id == session_id)
        {
            active.owner_count = active.owner_count.saturating_add(1);
        }
    }

    /// Observe the exact cancelled owner until its last reference is released.
    ///
    /// A3: called by `sym_to_sym` when a claim is deferred with
    /// `CancelledOwnerCleanup`, mirroring P2WLAN's
    /// `wait_for_hard_hard_claim_retry`. Waiting for the real release beats a
    /// blind sleep because the retry then has a chance to win the claim.
    pub async fn wait_for_cancelled_owner_release(
        &self,
        peer_id: &str,
        session_id: u64,
        max_wait: Duration,
    ) {
        let deadline = tokio::time::Instant::now() + max_wait;
        loop {
            let pending = self.lock().active.get(peer_id).is_some_and(|active| {
                active.session_id == session_id && active.cancellation.is_cancelled()
            });
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if !pending || remaining.is_zero() {
                return;
            }
            crate::foundation::time::sleep(crate::foundation::time::Duration::from_millis(
                remaining.min(Duration::from_millis(20)).as_millis() as u64,
            ))
            .await;
        }
    }

    /// Cancel the current owner without retiring its peer lifecycle.
    ///
    /// The connector cancels via the claimed permit; this direct cancel is a
    /// faithful port for a caller that owns no permit.
    ///
    /// Non-algorithm: P2WLAN session-lifecycle governance (② layer).
    #[allow(dead_code)]
    pub fn cancel(&self, peer_id: &str) {
        let mut state = self.lock();
        if let Some(active) = state.active.remove(peer_id) {
            active.cancellation.cancel();
        }
    }

    /// Retire one exact peer lifecycle (a real cancel-before-claim barrier).
    ///
    /// Faithful port; the connector retires through the claimed permit, so this
    /// direct lifecycle retire has no caller yet.
    ///
    /// Non-algorithm: needs a peer-session generation stream (EasyTier has
    /// none); P2WLAN session-lifecycle governance (② layer).
    #[allow(dead_code)]
    pub fn retire_peer_session(&self, peer_id: &str, peer_session_generation: u64) {
        let mut state = self.lock();
        state
            .retired_peer_sessions
            .entry(peer_id.to_string())
            .and_modify(|retired| *retired = (*retired).max(peer_session_generation))
            .or_insert(peer_session_generation);
        let should_remove = state
            .active
            .get(peer_id)
            .is_some_and(|active| active.peer_session_generation <= peer_session_generation);
        if should_remove && let Some(active) = state.active.remove(peer_id) {
            active.cancellation.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    #[test]
    fn second_same_priority_claim_is_deferred() {
        let dedup = PunchAttemptDeduplicator::new();
        let a = dedup.claim("p", 1, 0, 0, PUNCH_PRIORITY_SYNCHRONIZED, None, NOW);
        assert!(a.is_some());
        let claim =
            dedup.claim_with_rendezvous("p", 1, 0, 0, PUNCH_PRIORITY_SYNCHRONIZED, None, None, NOW);
        match claim {
            RendezvousPunchClaim::Deferred(d) => {
                assert_eq!(d.reason, PunchClaimDeferredReason::SameEpochActive)
            }
            other => panic!("expected deferred, got {other:?}"),
        }
    }

    #[test]
    fn higher_priority_preempts_and_cancels() {
        let dedup = PunchAttemptDeduplicator::new();
        let low = dedup
            .claim("p", 1, 0, 0, PUNCH_PRIORITY_BACKGROUND, None, NOW)
            .unwrap();
        let high = dedup
            .claim("p", 1, 0, 0, PUNCH_PRIORITY_HARD_HARD, None, NOW)
            .unwrap();
        assert!(low.is_cancelled());
        assert!(!high.is_cancelled());
    }

    #[test]
    fn lower_priority_is_deferred_behind_active() {
        let dedup = PunchAttemptDeduplicator::new();
        let _high = dedup
            .claim("p", 1, 0, 0, PUNCH_PRIORITY_HARD_HARD, None, NOW)
            .unwrap();
        let claim =
            dedup.claim_with_rendezvous("p", 1, 0, 0, PUNCH_PRIORITY_SYNCHRONIZED, None, None, NOW);
        match claim {
            RendezvousPunchClaim::Deferred(d) => {
                assert_eq!(d.reason, PunchClaimDeferredReason::LowerPriorityActive)
            }
            other => panic!("expected deferred, got {other:?}"),
        }
    }

    #[test]
    fn retired_peer_session_rejects_late_claim() {
        let dedup = PunchAttemptDeduplicator::new();
        dedup.retire_peer_session("p", 3);
        let claim =
            dedup.claim_with_rendezvous("p", 3, 0, 0, PUNCH_PRIORITY_SYNCHRONIZED, None, None, NOW);
        assert_eq!(claim, RendezvousPunchClaim::RejectedStalePeerSession);
    }

    #[test]
    fn first_send_protection_defers_a_preempting_refresh() {
        let dedup = PunchAttemptDeduplicator::new();
        let permit = dedup
            .claim(
                "p",
                1,
                0,
                0,
                PUNCH_PRIORITY_SYNCHRONIZED,
                Some(NOW + 1_000),
                NOW,
            )
            .unwrap();
        permit.mark_first_send_started(NOW);
        // A higher-priority (fresh prediction) claim would normally preempt, but
        // it is same-generation and inside the first-send guard, so it is folded.
        let claim = dedup.claim_with_rendezvous(
            "p",
            1,
            0,
            0,
            PUNCH_PRIORITY_FRESH_PREDICTION,
            None,
            None,
            NOW + 100,
        );
        match claim {
            RendezvousPunchClaim::Deferred(d) => {
                assert_eq!(d.reason, PunchClaimDeferredReason::FirstSendProtected)
            }
            other => panic!("expected deferred, got {other:?}"),
        }
    }

    #[test]
    fn same_priority_refresh_is_same_epoch_deferred() {
        let dedup = PunchAttemptDeduplicator::new();
        let _permit = dedup
            .claim(
                "p",
                1,
                0,
                0,
                PUNCH_PRIORITY_SYNCHRONIZED,
                Some(NOW + 1_000),
                NOW,
            )
            .unwrap();
        let claim = dedup.claim_with_rendezvous(
            "p",
            1,
            0,
            0,
            PUNCH_PRIORITY_SYNCHRONIZED,
            None,
            None,
            NOW + 100,
        );
        match claim {
            RendezvousPunchClaim::Deferred(d) => {
                assert_eq!(d.reason, PunchClaimDeferredReason::SameEpochActive)
            }
            other => panic!("expected deferred, got {other:?}"),
        }
    }

    #[test]
    fn owner_count_keeps_record_for_cleanup() {
        let dedup = PunchAttemptDeduplicator::new();
        let permit = dedup
            .claim("p", 1, 0, 0, PUNCH_PRIORITY_HARD_HARD, None, NOW)
            .unwrap();
        let cleanup = permit.clone_for_cleanup();
        drop(permit);
        // The cleanup owner still holds the record.
        assert_eq!(dedup.active_session_count(), 1);
        drop(cleanup);
        assert_eq!(dedup.active_session_count(), 0);
    }

    #[test]
    fn network_generation_change_preempts() {
        let dedup = PunchAttemptDeduplicator::new();
        let old = dedup
            .claim("p", 1, 1, 0, PUNCH_PRIORITY_SYNCHRONIZED, None, NOW)
            .unwrap();
        let new = dedup
            .claim("p", 1, 2, 0, PUNCH_PRIORITY_SYNCHRONIZED, None, NOW)
            .unwrap();
        assert!(old.is_cancelled());
        assert!(!new.is_cancelled());
    }

    #[test]
    fn retire_tombstone_is_monotonic() {
        let dedup = PunchAttemptDeduplicator::new();
        dedup.retire_peer_session("p", 5);
        dedup.retire_peer_session("p", 3); // older must not lower the tombstone
        let claim =
            dedup.claim_with_rendezvous("p", 4, 0, 0, PUNCH_PRIORITY_SYNCHRONIZED, None, None, NOW);
        assert_eq!(claim, RendezvousPunchClaim::RejectedStalePeerSession);
    }
}
