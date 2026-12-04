//! Background low-frequency retry loop.
//!
//! Ported from P2WLAN's `direct_runtime/probe_loop.rs`. When a direct path is
//! only reachable through an occasionally-open NAT (or the punch just missed),
//! the connector keeps a slow background retry alive while relay still works.
//! This bounds that retry to an explicit interval and attempt budget so it can
//! never spin, and reports when the budget is exhausted so the caller falls
//! back to relay.

use std::time::Duration;

/// Background intervals: a deliberately slow tick so a background retry never
/// competes with an ordinary punch or floods a rate-limited NAT.
pub const DEFAULT_PROBE_INTERVAL: Duration = Duration::from_secs(30);
/// Background attempts before the loop gives up and leaves relay in charge.
pub const DEFAULT_PROBE_ATTEMPTS: u32 = 6;

/// The retry governor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeLoop {
    retry_after_ms: u64,
    remaining: u32,
}

impl ProbeLoop {
    /// A loop is disabled when the interval is zero or the budget is zero
    /// (P2WLAN returns immediately in both cases).
    pub fn new(retry_after: Duration, attempts: u32) -> Self {
        Self {
            retry_after_ms: retry_after.as_millis() as u64,
            remaining: attempts,
        }
    }

    /// The default slow background loop.
    pub fn background() -> Self {
        Self::new(DEFAULT_PROBE_INTERVAL, DEFAULT_PROBE_ATTEMPTS)
    }

    pub fn is_enabled(&self) -> bool {
        self.retry_after_ms > 0 && self.remaining > 0
    }

    pub fn retry_after(&self) -> Duration {
        Duration::from_millis(self.retry_after_ms)
    }

    pub fn remaining(&self) -> u32 {
        self.remaining
    }

    /// Consume one background cycle. Returns whether a probe should run now.
    pub fn tick(&mut self) -> bool {
        if !self.is_enabled() {
            return false;
        }
        self.remaining -= 1;
        true
    }

    /// Sleep for one retry interval (no-op when disabled or zero).
    pub async fn sleep(&self) {
        if self.retry_after_ms > 0 {
            crate::foundation::time::sleep(crate::foundation::time::Duration::from_millis(
                self.retry_after_ms,
            ))
            .await;
        }
    }
}

/// Drive the loop, calling `probe` once per interval. The closure returns
/// `true` when the direct path is established (the loop then stops early).
///
/// This is the reusable core of P2WLAN's `run_direct_probe_loop`: the daemon's
/// version also manages candidate snapshots and STUN state, but the loop
/// skeleton — bounded interval ticks, early exit on success, silent stop when
/// the budget is exhausted — is what the connector needs.
pub async fn run_probe_loop<F, Fut>(mut loop_: ProbeLoop, mut probe: F)
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    if !loop_.is_enabled() {
        return;
    }
    let mut cycle = 0u32;
    while loop_.tick() {
        loop_.sleep().await;
        cycle += 1;
        if probe(cycle).await {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_loop_disabled_without_interval_or_budget() {
        assert!(!ProbeLoop::new(Duration::ZERO, 5).is_enabled());
        assert!(!ProbeLoop::new(Duration::from_secs(1), 0).is_enabled());
        assert!(ProbeLoop::new(Duration::from_secs(1), 5).is_enabled());
    }

    #[test]
    fn probe_loop_consumes_budget_then_stops() {
        let mut loop_ = ProbeLoop::new(Duration::from_secs(2), 3);
        assert!(loop_.tick());
        assert!(loop_.tick());
        assert!(loop_.tick());
        assert_eq!(loop_.remaining(), 0);
        assert!(!loop_.tick());
        assert!(!loop_.is_enabled());
    }

    #[test]
    fn probe_loop_exposes_interval() {
        let loop_ = ProbeLoop::new(Duration::from_millis(1500), 1);
        assert_eq!(loop_.retry_after(), Duration::from_millis(1500));
        assert_eq!(
            ProbeLoop::background().retry_after(),
            DEFAULT_PROBE_INTERVAL
        );
    }

    #[tokio::test]
    async fn runner_stops_early_on_success() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let calls = AtomicU32::new(0);
        run_probe_loop(ProbeLoop::new(Duration::from_millis(1), 5), |cycle| {
            let calls = &calls;
            async move {
                calls.fetch_add(1, Ordering::Relaxed);
                cycle == 2
            }
        })
        .await;
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn runner_runs_the_full_budget_without_success() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let calls = AtomicU32::new(0);
        run_probe_loop(ProbeLoop::new(Duration::from_millis(1), 4), |_| {
            let calls = &calls;
            async move {
                calls.fetch_add(1, Ordering::Relaxed);
                false
            }
        })
        .await;
        assert_eq!(calls.load(Ordering::Relaxed), 4);
    }
}
