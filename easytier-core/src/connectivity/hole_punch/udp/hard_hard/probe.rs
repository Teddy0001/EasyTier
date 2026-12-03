//! Bounded Hard↔Hard birthday sweep.
//!
//! Ported from P2WLAN's `hard_hard/probe.rs` sweep loop. The daemon version is
//! woven into its measurement/reporting machinery; the reusable core is the
//! pacing decision: within [`HARD_HARD_SWEEP_DEADLINE`], send one packet every
//! [`HARD_HARD_SWEEP_INTERVAL`] across the candidate target set, cycling the
//! ports from a shuffled pool so a shared CGNAT's fresh mappings are covered in
//! a bounded, well-spread order.

use std::time::Duration;

use super::plan::{sweep_packet_count, HARD_HARD_SWEEP_DEADLINE, HARD_HARD_SWEEP_INTERVAL};

/// One packet to send during the sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SweepPacket {
    /// Index into the caller's destination list.
    pub target_index: usize,
    /// Port to probe at that destination.
    pub port: u16,
}

/// A deterministic, bounded sweep over a candidate port pool.
///
/// The caller owns the actual sockets and the shuffled pool; this iterator only
/// decides *which* of the peer's freshly advertised ports to probe and in what
/// order, bounded by the sweep deadline.
#[derive(Debug, Clone)]
pub struct SweepIterator<'a> {
    pool: &'a [u16],
    cursor: usize,
    target_count: usize,
    remaining: usize,
}

impl<'a> SweepIterator<'a> {
    /// Build a sweep over `pool` for `target_count` destinations.
    ///
    /// `start_cursor` lets a retry resume where the previous attempt stopped
    /// (P2WLAN returns and re-feeds `next_port_index`).
    pub fn new(pool: &'a [u16], target_count: usize, start_cursor: usize) -> Self {
        let remaining = sweep_packet_count(target_count);
        Self {
            pool,
            cursor: if pool.is_empty() {
                0
            } else {
                start_cursor % pool.len()
            },
            target_count,
            remaining,
        }
    }

    /// The cursor to resume from on the next attempt.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    fn next_port(&mut self) -> Option<u16> {
        if self.pool.is_empty() {
            return None;
        }
        let port = self.pool[self.cursor % self.pool.len()];
        self.cursor = self.cursor.wrapping_add(1);
        Some(port)
    }
}

impl Iterator for SweepIterator<'_> {
    type Item = SweepPacket;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 || self.target_count == 0 {
            return None;
        }
        let target_index = (self.remaining - 1) % self.target_count;
        // Cycle newest-to-oldest so the most recently observed mapping is tried
        // first each round; the pool is already shuffled for spread.
        let port = self.next_port()?;
        self.remaining -= 1;
        Some(SweepPacket {
            target_index,
            port,
        })
    }
}

/// The pacing delay between two sweep packets.
pub fn sweep_interval() -> Duration {
    HARD_HARD_SWEEP_INTERVAL
}

/// The total wall time budget for one sweep.
pub fn sweep_deadline() -> Duration {
    HARD_HARD_SWEEP_DEADLINE
}

/// Whether a sweep that started at `start_ms` should stop by `now_ms`.
pub fn sweep_expired(start_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(start_ms) >= HARD_HARD_SWEEP_DEADLINE.as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_is_bounded_by_deadline() {
        let pool: Vec<u16> = (1..=1000).collect();
        let packets: Vec<_> = SweepIterator::new(&pool, 256, 0).collect();
        assert_eq!(packets.len(), sweep_packet_count(256));
        assert_eq!(packets.len(), 150);
    }

    #[test]
    fn sweep_cycles_targets_and_pool() {
        let pool: Vec<u16> = vec![100, 200, 300];
        let packets: Vec<_> = SweepIterator::new(&pool, 2, 0).collect();
        assert_eq!(packets.len(), 2);
        // target_index counts down from target_count-1.
        assert_eq!(packets[0].target_index, 1);
        assert_eq!(packets[1].target_index, 0);
        assert_eq!(packets[0].port, 100);
        assert_eq!(packets[1].port, 200);
    }

    #[test]
    fn sweep_resumes_from_cursor() {
        let pool: Vec<u16> = vec![10, 20, 30, 40];
        let mut it = SweepIterator::new(&pool, 1, 2);
        assert_eq!(it.next().unwrap().port, 30);
        let cursor = it.cursor();
        assert_eq!(cursor, 3);
        let resumed: Vec<_> = SweepIterator::new(&pool, 1, cursor).collect();
        assert_eq!(resumed[0].port, 40);
    }

    #[test]
    fn empty_pool_yields_nothing() {
        let pool: Vec<u16> = Vec::new();
        assert_eq!(SweepIterator::new(&pool, 8, 0).count(), 0);
    }

    #[test]
    fn sweep_expiry() {
        assert!(!sweep_expired(1000, 2000));
        assert!(sweep_expired(1000, 1000 + 3000));
    }
}
