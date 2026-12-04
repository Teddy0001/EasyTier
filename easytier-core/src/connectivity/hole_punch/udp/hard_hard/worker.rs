//! Hard↔Hard session worker orchestration.
//!
//! Ported from P2WLAN's `direct_runtime` worker skeleton
//! (`run_owned_punch_session_with_deadline` in `punch_dedup.rs` plus the
//! spawned worker bodies in `initiator.rs` / `micro_window.rs`). The daemon
//! spawns one worker per claimed session that waits for the shared
//! `punch_at_ms`, then runs a bounded send under a deadline, with cancellation
//! observed at every step. This module is the reusable orchestration: the wait,
//! the deadline race and the three-way outcome attribution.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// External lifecycle cancellation for one worker.
#[derive(Debug, Default)]
pub struct SessionCancellation {
    cancelled: AtomicBool,
}

impl SessionCancellation {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

/// The terminal attribution of one bounded send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOutcome {
    /// The send ran to completion.
    Completed,
    /// The session was cancelled while waiting or sending.
    Cancelled,
    /// The send exceeded its bounded deadline.
    DeadlineExceeded,
}

/// Wait until the shared `punch_at_ms`, observing cancellation.
///
/// Returns `false` when cancelled before the deadline; `true` when it is time
/// to send (including a stale/deadline-absent deadline, which sends now).
pub async fn wait_until_punch_at(
    punch_at_ms: Option<u64>,
    now_ms: u64,
    cancellation: &SessionCancellation,
) -> bool {
    let delay = super::super::rendezvous::relay_assisted_delay(punch_at_ms, now_ms);
    if cancellation.is_cancelled() {
        return false;
    }
    if delay.is_zero() {
        return true;
    }
    let sleep = crate::foundation::time::sleep(crate::foundation::time::Duration::from_millis(
        delay.as_millis() as u64,
    ));
    tokio::pin!(sleep);
    tokio::select! {
        _ = &mut sleep => !cancellation.is_cancelled(),
        _ = wait_for_cancel(cancellation) => false,
    }
}

/// Block until cancellation, for `select!` use.
async fn wait_for_cancel(cancellation: &SessionCancellation) {
    loop {
        if cancellation.is_cancelled() {
            return;
        }
        crate::foundation::time::sleep(crate::foundation::time::Duration::from_millis(5)).await;
    }
}

/// Run one bounded send under a deadline, observing cancellation.
///
/// `send` is the actual transmission future; this wrapper only attributes the
/// outcome and returns the send's value when it completed. It mirrors P2WLAN's
/// `run_owned_punch_session_with_deadline`.
pub async fn run_bounded_send<F, Fut, T>(
    cancellation: &SessionCancellation,
    deadline: Duration,
    now_ms: u64,
    punch_at_ms: Option<u64>,
    send: F,
) -> (SessionOutcome, Option<T>)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = T>,
{
    if !wait_until_punch_at(punch_at_ms, now_ms, cancellation).await {
        return (SessionOutcome::Cancelled, None);
    }
    let send = send();
    tokio::pin!(send);
    let timeout = crate::foundation::time::sleep(crate::foundation::time::Duration::from_millis(
        deadline.as_millis() as u64,
    ));
    tokio::pin!(timeout);
    tokio::select! {
        value = &mut send => {
            if cancellation.is_cancelled() {
                (SessionOutcome::Cancelled, None)
            } else {
                (SessionOutcome::Completed, Some(value))
            }
        }
        _ = &mut timeout => (SessionOutcome::DeadlineExceeded, None),
        _ = wait_for_cancel(cancellation) => (SessionOutcome::Cancelled, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[tokio::test]
    async fn completed_when_send_finishes() {
        let cancellation = SessionCancellation::new();
        let ran = AtomicU32::new(0);
        let outcome = run_bounded_send(
            &cancellation,
            Duration::from_secs(5),
            1_000_000,
            None,
            || {
                let ran = &ran;
                async move {
                    ran.fetch_add(1, Ordering::Relaxed);
                }
            },
        )
        .await;
        assert_eq!(outcome.0, SessionOutcome::Completed);
        assert_eq!(ran.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn deadline_exceeded_when_send_hangs() {
        let cancellation = SessionCancellation::new();
        let outcome = run_bounded_send(
            &cancellation,
            Duration::from_millis(20),
            1_000_000,
            None,
            || async {
                crate::foundation::time::sleep(crate::foundation::time::Duration::from_secs(30))
                    .await;
            },
        )
        .await;
        assert_eq!(outcome.0, SessionOutcome::DeadlineExceeded);
    }

    #[tokio::test]
    async fn cancelled_before_send() {
        let cancellation = SessionCancellation::new();
        cancellation.cancel();
        let outcome = run_bounded_send(
            &cancellation,
            Duration::from_secs(5),
            1_000_000,
            None,
            || async {},
        )
        .await;
        assert_eq!(outcome.0, SessionOutcome::Cancelled);
    }

    #[tokio::test]
    async fn wait_until_punch_at_respects_cancellation() {
        let cancellation = SessionCancellation::new();
        let c = cancellation.clone();
        tokio::spawn(async move {
            crate::foundation::time::sleep(crate::foundation::time::Duration::from_millis(10))
                .await;
            c.cancel();
        });
        // Deadline far in the future; the cancel should win.
        let ready = wait_until_punch_at(Some(1_000_000 + 60_000), 1_000_000, &cancellation).await;
        assert!(!ready);
    }

    #[tokio::test]
    async fn immediate_when_deadline_stale_or_absent() {
        let cancellation = SessionCancellation::new();
        assert!(wait_until_punch_at(None, 1_000_000, &cancellation).await);
        assert!(wait_until_punch_at(Some(900_000), 1_000_000, &cancellation).await);
    }
}
