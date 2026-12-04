//! Bounded HTTP-command delivery queue.
//!
//! Ported from P2WLAN's `control` `HardHardStartAckDelivery` (and the
//! `queue_hard_hard_start_ack` / `send_hard_hard_barrier` call sites). The
//! daemon queues a barrier command with a *prepaid* attempt budget so the
//! READY/SYNC ack cannot be retried forever, and the delivery is tied to the
//! session's cancellation and its (immutable) rendezvous deadline.
//!
//! Here the transport is abstracted: the caller supplies a closure that
//! performs one send, and the queue owns the retry budget, the deadline and the
//! prepaid-credit accounting.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use super::hard_hard::worker::SessionCancellation;
use super::rendezvous::RELAY_ASSISTED_PUNCH_LEAD;

/// Maximum attempts one barrier ACK may spend.
pub const HARD_HARD_START_ACK_MAX_ATTEMPTS: u32 = 3;
/// Extra delay between barrier retries.
pub const BARRIER_RETRY_DELAY: Duration = Duration::from_millis(100);

/// A prepaid command budget. Retries draw down credits; every optional retry
/// must reserve its credit before the worker takes ownership of the command.
#[derive(Debug, Clone)]
pub struct DeliveryCredits {
    remaining: Arc<AtomicU32>,
}

impl DeliveryCredits {
    pub fn new(prepaid: u32) -> Self {
        Self {
            remaining: Arc::new(AtomicU32::new(prepaid)),
        }
    }

    pub fn remaining(&self) -> u32 {
        self.remaining.load(Ordering::Acquire)
    }

    /// Reserve one credit; `false` when exhausted.
    pub fn try_reserve(&self) -> bool {
        let mut current = self.remaining.load(Ordering::Acquire);
        loop {
            if current == 0 {
                return false;
            }
            match self.remaining.compare_exchange_weak(
                current,
                current - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }
}

/// The terminal result of a queued delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryOutcome {
    /// The command was delivered within the budget.
    Delivered,
    /// The prepaid attempt budget was exhausted.
    BudgetExhausted,
    /// The session was cancelled (or the deadline passed) before delivery.
    Cancelled,
}

/// One queued barrier command.
#[derive(Debug, Clone)]
pub struct QueuedCommand {
    pub credits: DeliveryCredits,
    /// The immutable rendezvous deadline; the queue never extends it.
    pub deadline_ms: u64,
}

impl QueuedCommand {
    /// Queue a command with `attempts` prepaid credits and the given deadline.
    pub fn queue(attempts: u32, deadline_ms: u64) -> Self {
        Self {
            credits: DeliveryCredits::new(attempts),
            deadline_ms,
        }
    }
}

/// Run a queued command: attempt `send` up to the prepaid budget, stopping on
/// success, cancellation, or the deadline.
///
/// `now_ms` is the current monotonic time; `send` returns `true` when the
/// command was accepted.
pub async fn deliver<F, Fut>(
    command: &QueuedCommand,
    cancellation: &SessionCancellation,
    mut now_ms: impl FnMut() -> u64,
    mut send: F,
) -> DeliveryOutcome
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    loop {
        if cancellation.is_cancelled() {
            return DeliveryOutcome::Cancelled;
        }
        if now_ms()
            >= command
                .deadline_ms
                .saturating_add(RELAY_ASSISTED_PUNCH_LEAD.as_millis() as u64)
        {
            return DeliveryOutcome::Cancelled;
        }
        if !command.credits.try_reserve() {
            return DeliveryOutcome::BudgetExhausted;
        }
        if send().await {
            return DeliveryOutcome::Delivered;
        }
        // Sleep toward the next retry, but stay deadline/cancel-aware.
        let delay = BARRIER_RETRY_DELAY.as_millis() as u64;
        crate::foundation::time::sleep(crate::foundation::time::Duration::from_millis(delay)).await;
        if command.credits.remaining() == 0 {
            return DeliveryOutcome::BudgetExhausted;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn credits_are_exhausted_exactly() {
        let credits = DeliveryCredits::new(2);
        assert!(credits.try_reserve());
        assert!(credits.try_reserve());
        assert!(!credits.try_reserve());
        assert_eq!(credits.remaining(), 0);
    }

    #[tokio::test]
    async fn delivers_on_first_success() {
        let command = QueuedCommand::queue(HARD_HARD_START_ACK_MAX_ATTEMPTS, 1_000_000);
        let cancellation = SessionCancellation::new();
        let calls = AtomicU32::new(0);
        let outcome = deliver(
            &command,
            &cancellation,
            || 1_000,
            || async {
                calls.fetch_add(1, Ordering::Relaxed);
                true
            },
        )
        .await;
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn exhausts_the_prepaid_budget() {
        let command = QueuedCommand::queue(2, 1_000_000);
        let cancellation = SessionCancellation::new();
        let calls = AtomicU32::new(0);
        let outcome = deliver(
            &command,
            &cancellation,
            || 1_000,
            || async {
                calls.fetch_add(1, Ordering::Relaxed);
                false
            },
        )
        .await;
        assert_eq!(outcome, DeliveryOutcome::BudgetExhausted);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn cancelled_before_send() {
        let command = QueuedCommand::queue(3, 1_000_000);
        let cancellation = SessionCancellation::new();
        cancellation.cancel();
        let outcome = deliver(&command, &cancellation, || 1_000, || async { true }).await;
        assert_eq!(outcome, DeliveryOutcome::Cancelled);
    }

    #[tokio::test]
    async fn stale_deadline_cancels() {
        let command = QueuedCommand::queue(3, 1_000_000);
        let cancellation = SessionCancellation::new();
        // now is far past the deadline + lead.
        let outcome = deliver(&command, &cancellation, || 10_000_000, || async { true }).await;
        assert_eq!(outcome, DeliveryOutcome::Cancelled);
    }
}
