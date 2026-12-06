//! One bounded clock for every worker in a Hard↔Hard sweep.
//!
//! Ported from P2WLAN's `client/daemon/src/udp/punch_pacing.rs`. The daemon
//! version also implements probe-admission classes; the reusable core is the
//! pacing decision itself, which is what keeps a multi-socket birthday wave
//! from bursting into the NAT all at once.
//!
//! Reservations contain no packets and never hold a lock while waiting or
//! sending: a worker takes a slot, releases the lock, then sleeps until it.
//!
//! `wait_turn`/`with_window` are consumed by the birthday window in
//! `connector.rs`; the remaining helpers are part of the ported surface and
//! are exercised by this module's tests.

#![allow(dead_code)]

use std::sync::Mutex;
use std::time::Duration;

use crate::foundation::time::{Instant, sleep_until};

/// Gap between consecutive probe slots across all workers.
pub const HARD_HARD_PROBE_SPACING: Duration = Duration::from_millis(5);

/// How long a bounded first wave may take, before its forecast expires.
///
/// Admission contention may still reject individual sends; this is a
/// scheduling allowance, not a credit reservation, and it never extends the
/// physical-send deadline.
pub fn hard_hard_first_wave_pacing_margin(new_pairs: usize) -> Duration {
    HARD_HARD_PROBE_SPACING.saturating_mul(new_pairs.min(32) as u32) + Duration::from_millis(50)
}

/// Shared pacing clock for one sweep.
pub struct HardHardProbePacer {
    state: Mutex<PacerState>,
    deadline: Instant,
}

struct PacerState {
    next: Instant,
    stop: Option<&'static str>,
}

impl HardHardProbePacer {
    /// A pacer bounded by the standard sweep deadline.
    pub fn new() -> Self {
        Self::with_window(super::plan::HARD_HARD_SWEEP_DEADLINE)
    }

    /// A pacer bounded by an explicit window (used by tests and short sweeps).
    pub fn with_window(window: Duration) -> Self {
        let now = Instant::now();
        Self {
            state: Mutex::new(PacerState {
                next: now,
                stop: None,
            }),
            deadline: now + window,
        }
    }

    /// Reserve the next slot and wait until it is due.
    ///
    /// Returns `false` when the sweep was stopped or the deadline passed, which
    /// is the signal for a worker to end. At most the bounded worker count can
    /// reserve future slots at once; dropping a cancelled wait merely leaves an
    /// unused slot, so no permit or budget is consumed by cancellation.
    pub async fn wait_turn(&self) -> bool {
        let slot = {
            let now = Instant::now();
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.stop.is_some() {
                return false;
            }
            let slot = state.next.max(now);
            if slot >= self.deadline {
                return false;
            }
            state.next = slot + HARD_HARD_PROBE_SPACING;
            slot
        };
        sleep_until(slot).await;
        self.stop_reason().is_none() && Instant::now() < self.deadline
    }

    /// Stop the sweep; every current and future `wait_turn` returns `false`.
    pub fn stop(&self, reason: &'static str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.stop = state.stop.or(Some(reason));
    }

    pub fn stop_reason(&self) -> Option<&'static str> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stop
    }

    /// Remaining wall time before the deadline closes.
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

impl Default for HardHardProbePacer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test(start_paused = true)]
    async fn pacing_bounds_slots_across_workers() {
        let pacer = Arc::new(HardHardProbePacer::new());
        let start = Instant::now();
        let mut workers = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let pacer = pacer.clone();
            workers.spawn(async move {
                let mut sent = Vec::new();
                for _ in 0..64 {
                    assert!(pacer.wait_turn().await);
                    sent.push(Instant::now());
                }
                sent
            });
        }
        let mut sent = Vec::new();
        while let Some(result) = workers.join_next().await {
            sent.extend(result.unwrap());
        }
        // 8 workers x 64 turns = 512 slots, all inside the sweep deadline.
        assert_eq!(sent.len(), 512);
        sent.sort_unstable();
        let span = sent[sent.len() - 1] - start;
        assert!(
            span < super::super::plan::HARD_HARD_SWEEP_DEADLINE,
            "sweep took {span:?}"
        );
        // Slots are spaced, not bursted: no two consecutive slots are closer
        // than one spacing interval.
        for pair in sent.windows(2) {
            assert!(
                pair[1] - pair[0] >= HARD_HARD_PROBE_SPACING,
                "slots {:?} and {:?} are closer than the spacing",
                pair[0],
                pair[1]
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_wait_does_not_consume_or_deadlock() {
        let pacer = HardHardProbePacer::with_window(Duration::from_millis(10));
        assert!(pacer.wait_turn().await);
        // A dropped reservation leaves no lock held...
        drop(Box::pin(pacer.wait_turn()));
        // ...so a later reservation still makes progress.
        tokio::time::advance(Duration::from_millis(20)).await;
        assert!(!pacer.wait_turn().await, "deadline must close the window");
    }

    #[tokio::test(start_paused = true)]
    async fn stop_ends_reserved_and_future_slots() {
        let pacer = HardHardProbePacer::new();
        assert!(pacer.wait_turn().await);
        let stop = "confirmation_credit_reserved";
        pacer.stop(stop);
        assert_eq!(pacer.stop_reason(), Some(stop));
        // Even with the deadline far away, a stopped pacer refuses.
        assert!(!pacer.wait_turn().await);
        // `stop` is idempotent and keeps the first reason.
        pacer.stop("later_reason");
        assert_eq!(pacer.stop_reason(), Some(stop));
    }

    #[tokio::test(start_paused = true)]
    async fn deadline_ends_the_window() {
        let pacer = HardHardProbePacer::with_window(Duration::from_millis(20));
        assert!(pacer.wait_turn().await);
        tokio::time::advance(Duration::from_millis(30)).await;
        assert!(!pacer.wait_turn().await);
    }

    #[test]
    fn first_wave_margin_is_bounded() {
        // The margin grows with the pair count but saturates at 32 pairs.
        let small = hard_hard_first_wave_pacing_margin(1);
        let mid = hard_hard_first_wave_pacing_margin(16);
        let big = hard_hard_first_wave_pacing_margin(32);
        let huge = hard_hard_first_wave_pacing_margin(1_000);
        assert!(small < mid);
        assert!(mid < big);
        assert_eq!(big, huge, "margin must saturate at 32 pairs");
        assert!(small >= Duration::from_millis(50));
    }
}
