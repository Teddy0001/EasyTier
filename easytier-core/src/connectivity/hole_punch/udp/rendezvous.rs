//! Relay-coordinated rendezvous windows.
//!
//! Ported from P2WLAN's `direct_runtime/c0_rendezvous.rs` and
//! `direct_runtime/hole_punch/micro_window.rs`. Both are "small, bounded,
//! relay-coordinated retry windows" that give the two endpoints a common
//! `punch_at_ms`:
//!
//! - the **C=0 fresh-fresh** pair aligns the local freshly-measured mapping and
//!   the remote fresh predicted endpoints to the *same* canonical instant;
//! - the **peer-reflexive micro-window** is the separate relay-coordinated
//!   retry that keeps a just-observed mapping warm without falling through to
//!   the full candidate × socket traversal.
//!
//! The daemon version owns the shared deduplicator and socket pool; here the
//! reusable core is the scheduling math (the canonical delay, the bounded
//! target selection and the window/deadline bounds) plus the fixed-step
//! rendezvous ordering from [`super::hard_hard::plan`].

use std::net::SocketAddr;
use std::time::Duration;

pub use super::hard_hard::plan::{
    bounded_prediction_window, fixed_step_rendezvous_order, fixed_step_rendezvous_targets,
};

/// Wall-clock lead subtracted from a shared `punch_at_ms` so the packet reaches
/// the peer's NAT filtering table at the intended instant.
pub const RELAY_ASSISTED_PUNCH_LEAD: Duration = Duration::from_millis(250);

/// A relay-coordinated micro-window probes only a couple of trusted endpoints
/// rather than the full candidate set.
pub const MICRO_WINDOW_MAX_TARGETS: usize = 2;
/// Interval between micro-window packets.
pub const MICRO_WINDOW_INTERVAL: Duration = Duration::from_millis(20);
/// Attempts per micro-window.
pub const MICRO_WINDOW_ATTEMPTS: u32 = 2;
/// Bounded lifetime of one micro-window.
pub const MICRO_WINDOW_DEADLINE: Duration = Duration::from_secs(1);

/// The C=0 synchronized pair reuses the micro-window bound.
pub const C0_RENDEZVOUS_DEADLINE: Duration = MICRO_WINDOW_DEADLINE;
pub const C0_RENDEZVOUS_ATTEMPTS: u32 = MICRO_WINDOW_ATTEMPTS;

/// The shared punch instant when the caller has no canonical deadline.
pub fn relay_assisted_punch_at_ms(now_ms: u64) -> u64 {
    now_ms.saturating_add(RELAY_ASSISTED_PUNCH_LEAD.as_millis() as u64)
}

/// How long to wait before sending, given a shared `punch_at_ms`.
///
/// A future deadline waits `punch_at_ms - now - lead`; a past deadline (stale)
/// returns zero so the caller punches immediately (P2WLAN logs and sends now).
pub fn relay_assisted_delay(punch_at_ms: Option<u64>, now_ms: u64) -> Duration {
    let Some(punch_at_ms) = punch_at_ms else {
        return Duration::ZERO;
    };
    if punch_at_ms > now_ms {
        return Duration::from_millis(punch_at_ms - now_ms)
            .saturating_sub(RELAY_ASSISTED_PUNCH_LEAD);
    }
    Duration::ZERO
}

/// Whether a shared deadline is stale enough that a caller should log it.
pub fn deadline_is_stale(punch_at_ms: Option<u64>, now_ms: u64) -> bool {
    punch_at_ms.is_some_and(|deadline| now_ms > deadline)
}

/// De-duplicate and cap the trusted endpoints a micro-window may probe.
pub fn micro_window_targets(candidates: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut targets = Vec::with_capacity(MICRO_WINDOW_MAX_TARGETS);
    let mut seen = std::collections::HashSet::new();
    for candidate in candidates {
        if seen.insert(candidate) {
            targets.push(candidate);
        }
        if targets.len() == MICRO_WINDOW_MAX_TARGETS {
            break;
        }
    }
    targets
}

/// One bounded, relay-coordinated send window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MicroWindow {
    pub interval_ms: u64,
    pub attempts: u32,
    pub deadline_ms: u64,
}

impl MicroWindow {
    /// The micro-window shape.
    pub fn micro() -> Self {
        Self {
            interval_ms: MICRO_WINDOW_INTERVAL.as_millis() as u64,
            attempts: MICRO_WINDOW_ATTEMPTS,
            deadline_ms: MICRO_WINDOW_DEADLINE.as_millis() as u64,
        }
    }

    /// The C=0 synchronized shape (same bound, distinct name/priority).
    pub fn c0() -> Self {
        Self {
            interval_ms: MICRO_WINDOW_INTERVAL.as_millis() as u64,
            attempts: C0_RENDEZVOUS_ATTEMPTS,
            deadline_ms: C0_RENDEZVOUS_DEADLINE.as_millis() as u64,
        }
    }

    /// Whether the window is still open `elapsed_ms` after it started.
    pub fn is_open(&self, elapsed_ms: u64) -> bool {
        elapsed_ms < self.deadline_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::from(([1, 2, 3, 4], port))
    }

    #[test]
    fn relay_assisted_delay_subtracts_the_lead() {
        let now = 1_000_000;
        assert_eq!(
            relay_assisted_delay(Some(now + 1_000), now),
            Duration::from_millis(750)
        );
        // Within the lead: no wait.
        assert_eq!(relay_assisted_delay(Some(now + 100), now), Duration::ZERO);
        // Past deadline: send immediately.
        assert_eq!(relay_assisted_delay(Some(now - 5_000), now), Duration::ZERO);
        assert_eq!(relay_assisted_delay(None, now), Duration::ZERO);
    }

    #[test]
    fn relay_assisted_punch_at_adds_the_lead() {
        assert_eq!(
            relay_assisted_punch_at_ms(1_000_000),
            1_000_000 + RELAY_ASSISTED_PUNCH_LEAD.as_millis() as u64
        );
        assert!(deadline_is_stale(Some(999_999), 1_000_000));
        assert!(!deadline_is_stale(Some(1_000_001), 1_000_000));
    }

    #[test]
    fn micro_window_is_bounded() {
        assert_eq!(MicroWindow::micro().attempts, 2);
        assert_eq!(MicroWindow::c0().attempts, 2);
        assert!(MicroWindow::micro().is_open(500));
        assert!(!MicroWindow::micro().is_open(1_500));
    }

    #[test]
    fn micro_window_targets_dedup_and_cap() {
        let targets = micro_window_targets(vec![
            addr(1),
            addr(2),
            addr(1),
            addr(3),
        ]);
        assert_eq!(targets, vec![addr(1), addr(2)]);
        assert!(micro_window_targets(Vec::new()).is_empty());
    }
}
