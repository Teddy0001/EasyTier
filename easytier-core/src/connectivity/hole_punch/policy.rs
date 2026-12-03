use crate::proto::common::PeerFeatureFlag;

#[derive(Debug)]
pub struct BackOff {
    backoffs_ms: Vec<u64>,
    current_idx: usize,
}

impl BackOff {
    pub fn new(backoffs_ms: Vec<u64>) -> Self {
        Self {
            backoffs_ms,
            current_idx: 0,
        }
    }

    pub fn next_backoff(&mut self) -> u64 {
        let backoff = self.backoffs_ms[self.current_idx];
        self.current_idx = (self.current_idx + 1).min(self.backoffs_ms.len() - 1);
        backoff
    }

    pub fn rollback(&mut self) {
        self.current_idx = self.current_idx.saturating_sub(1);
    }

    pub async fn sleep_for_next_backoff(&mut self) {
        let backoff = self.next_backoff();
        if backoff > 0 {
            crate::foundation::time::sleep(crate::foundation::time::Duration::from_millis(backoff))
                .await;
        }
    }
}

/// Background low-frequency retry governor.
///
/// Ported from P2WLAN's `direct_runtime/probe_loop.rs`. When a direct path is
/// only reachable through an occasionally-open NAT (or the punch just missed),
/// the connector keeps a slow background retry alive while relay still works.
/// This bounds that retry to an explicit interval and attempt budget so it can
/// never spin, and reports when the budget is exhausted so the caller can fall
/// back to relay.
#[derive(Debug, Clone)]
pub struct ProbeLoop {
    retry_after_ms: u64,
    remaining: u32,
}

impl ProbeLoop {
    /// A loop is disabled when the interval is zero or the budget is zero
    /// (P2WLAN returns immediately in both cases).
    pub fn new(retry_after: std::time::Duration, attempts: u32) -> Self {
        Self {
            retry_after_ms: retry_after.as_millis() as u64,
            remaining: attempts,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.retry_after_ms > 0 && self.remaining > 0
    }

    pub fn retry_after(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.retry_after_ms)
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

pub fn should_try_p2p_with_peer(
    feature_flag: Option<&PeerFeatureFlag>,
    allow_public_server: bool,
    local_disable_p2p: bool,
    local_need_p2p: bool,
) -> bool {
    feature_flag
        .map(|flag| {
            (allow_public_server || !flag.is_public_server)
                && (!local_disable_p2p || flag.need_p2p)
                && (!flag.disable_p2p || local_need_p2p)
        })
        .unwrap_or(!local_disable_p2p)
}

pub fn should_background_p2p_with_peer(
    feature_flag: Option<&PeerFeatureFlag>,
    allow_public_server: bool,
    lazy_p2p: bool,
    local_disable_p2p: bool,
    local_need_p2p: bool,
) -> bool {
    should_try_p2p_with_peer(
        feature_flag,
        allow_public_server,
        local_disable_p2p,
        local_need_p2p,
    ) && (!lazy_p2p || feature_flag.map(|flag| flag.need_p2p).unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_saturates_and_can_rollback() {
        let mut backoff = BackOff::new(vec![10, 20]);

        assert_eq!(backoff.next_backoff(), 10);
        assert_eq!(backoff.next_backoff(), 20);
        assert_eq!(backoff.next_backoff(), 20);
        backoff.rollback();
        assert_eq!(backoff.next_backoff(), 10);
    }

    #[test]
    fn lazy_background_p2p_requires_need_p2p() {
        let no_need_p2p = PeerFeatureFlag {
            need_p2p: false,
            ..Default::default()
        };
        let need_p2p = PeerFeatureFlag {
            need_p2p: true,
            ..Default::default()
        };

        assert!(should_background_p2p_with_peer(
            Some(&no_need_p2p),
            false,
            false,
            false,
            false
        ));
        assert!(!should_background_p2p_with_peer(
            Some(&no_need_p2p),
            false,
            true,
            false,
            false
        ));
        assert!(should_background_p2p_with_peer(
            Some(&need_p2p),
            false,
            true,
            false,
            false
        ));
    }

    #[test]
    fn p2p_policy_respects_public_server_setting() {
        let public_server = PeerFeatureFlag {
            is_public_server: true,
            ..Default::default()
        };

        assert!(!should_try_p2p_with_peer(
            Some(&public_server),
            false,
            false,
            false
        ));
        assert!(should_try_p2p_with_peer(
            Some(&public_server),
            true,
            false,
            false
        ));
        assert!(!should_background_p2p_with_peer(
            Some(&public_server),
            false,
            false,
            false,
            false
        ));
        assert!(should_background_p2p_with_peer(
            Some(&public_server),
            true,
            false,
            false,
            false
        ));
    }

    #[test]
    fn disable_p2p_only_allows_need_p2p_exceptions() {
        let normal_peer = PeerFeatureFlag::default();
        let need_peer = PeerFeatureFlag {
            need_p2p: true,
            ..Default::default()
        };
        let disable_peer = PeerFeatureFlag {
            disable_p2p: true,
            ..Default::default()
        };
        let disable_need_peer = PeerFeatureFlag {
            disable_p2p: true,
            need_p2p: true,
            ..Default::default()
        };

        assert!(should_try_p2p_with_peer(
            Some(&normal_peer),
            false,
            false,
            false
        ));
        assert!(should_try_p2p_with_peer(None, false, false, false));
        assert!(!should_try_p2p_with_peer(None, false, true, false));
        assert!(!should_try_p2p_with_peer(
            Some(&normal_peer),
            false,
            true,
            false
        ));
        assert!(should_try_p2p_with_peer(
            Some(&need_peer),
            false,
            true,
            false
        ));
        assert!(!should_try_p2p_with_peer(
            Some(&disable_peer),
            false,
            false,
            false
        ));
        assert!(should_try_p2p_with_peer(
            Some(&disable_peer),
            false,
            false,
            true
        ));
        assert!(should_try_p2p_with_peer(
            Some(&disable_need_peer),
            false,
            true,
            true
        ));
        assert!(!should_try_p2p_with_peer(
            Some(&disable_need_peer),
            false,
            true,
            false
        ));
    }

    #[test]
    fn probe_loop_disabled_without_interval_or_budget() {
        assert!(!ProbeLoop::new(std::time::Duration::ZERO, 5).is_enabled());
        assert!(!ProbeLoop::new(std::time::Duration::from_secs(1), 0).is_enabled());
        assert!(ProbeLoop::new(std::time::Duration::from_secs(1), 5).is_enabled());
    }

    #[test]
    fn probe_loop_consumes_budget_then_stops() {
        let mut loop_ = ProbeLoop::new(std::time::Duration::from_secs(2), 3);
        assert!(loop_.tick());
        assert!(loop_.tick());
        assert!(loop_.tick());
        assert_eq!(loop_.remaining(), 0);
        // Budget exhausted: no further probes.
        assert!(!loop_.tick());
        assert!(!loop_.is_enabled());
    }

    #[test]
    fn probe_loop_exposes_interval() {
        let loop_ = ProbeLoop::new(std::time::Duration::from_millis(1500), 1);
        assert_eq!(loop_.retry_after(), std::time::Duration::from_millis(1500));
    }
}
