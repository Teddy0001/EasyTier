//! Hard↔Hard rendezvous plan: constants, punch-window validation, birthday
//! budget, sweep schedule and the fixed-step rendezvous ordering.
//!
//! Ported from P2WLAN's `hard_hard/coordination.rs` and
//! `client/nat/src/mapping/rendezvous.rs`.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::Duration;

use super::super::port_model::{
    MAX_PREDICTED_PORTS, ModelRejection, PortModel, PortModelKind, PredictionCandidate,
    PredictionReason,
};

/// Shared lead before both sides start sweeping so their send windows overlap.
pub const HARD_HARD_PUNCH_LEAD: Duration = Duration::from_millis(3_500);
/// Minimum lead needed to deliver a reciprocal response before the sweep.
pub const HARD_HARD_MIN_RESPONSE_LEAD: Duration = Duration::from_millis(1_250);
/// Keep the speculative session hot only for the measured rendezvous window.
pub const HARD_HARD_SESSION_TTL: Duration = Duration::from_secs(8);
/// Total wall time a birthday sweep may spend sending.
pub const HARD_HARD_SWEEP_DEADLINE: Duration = Duration::from_secs(3);
/// Interval between sweep packets.
pub const HARD_HARD_SWEEP_INTERVAL: Duration = Duration::from_millis(20);
/// Cap on advertised prediction targets.
pub const HARD_HARD_MAX_PREDICTION_TARGETS: usize = 32;
/// Cap on birthday (blind sweep) targets.
pub const HARD_HARD_MAX_BIRTHDAY_TARGETS: usize = 256;
/// Width of the centered window a primed listener douses around the peer's
/// advertised port before its listener-to-listener handshake.
///
/// The peer's advertised port is a prediction from its own STUN measurement.
/// The external-port allocator is shared per host, so concurrent allocations
/// (the sweep array, the periodic STUN routine, the scenario's
/// post-measurement `--consume` noise) advance it before the peer's first real
/// send: the peer's actual listener mapping lands up to a few tens of ports
/// away from the advertised one, in either direction (measured offsets of +21
/// and +14). Under strict address+port-dependent filtering the peer only admits
/// a packet whose source equals the destination its listener mapping was
/// created toward, so a single target cannot form the reciprocal pair. The
/// centered half-width must therefore exceed the largest plausible offset.
pub const HARD_HARD_LISTENER_WINDOW: usize = 33;
/// Tolerance around the translated server-clock rendezvous deadline.
pub const HARD_HARD_RESPONSE_DEADLINE_TOLERANCE: Duration = Duration::from_millis(250);

const PRESERVED_PREDICTION_PREFIX: usize = 8;

/// Where a planned punch time sits relative to now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardHardPunchWindow {
    /// Too close to deliver the reciprocal response.
    TooSoon,
    /// Usable rendezvous window.
    Usable,
    /// Beyond the fresh-session lifetime.
    BeyondFreshLifetime,
}

/// Classify a planned punch time against the current time.
pub fn punch_window(now_ms: u64, punch_at_ms: u64) -> HardHardPunchWindow {
    if punch_at_ms <= now_ms.saturating_add(HARD_HARD_MIN_RESPONSE_LEAD.as_millis() as u64) {
        HardHardPunchWindow::TooSoon
    } else if punch_at_ms > now_ms.saturating_add(HARD_HARD_SESSION_TTL.as_millis() as u64) {
        HardHardPunchWindow::BeyondFreshLifetime
    } else {
        HardHardPunchWindow::Usable
    }
}

/// Whether a planned punch time is currently usable.
pub fn punch_window_is_usable(now_ms: u64, punch_at_ms: u64) -> bool {
    punch_window(now_ms, punch_at_ms) == HardHardPunchWindow::Usable
}

/// Whether a received deadline is within tolerance of the expected one.
pub fn response_deadline_matches(expected_ms: u64, received_ms: u64) -> bool {
    expected_ms.abs_diff(received_ms) <= HARD_HARD_RESPONSE_DEADLINE_TOLERANCE.as_millis() as u64
}

/// Number of sweep steps available within the sweep deadline.
pub fn sweep_steps() -> usize {
    (HARD_HARD_SWEEP_DEADLINE.as_millis() / HARD_HARD_SWEEP_INTERVAL.as_millis().max(1)) as usize
}

/// Clamp a requested birthday level to the protocol budget.
pub fn birthday_budget(level: u16) -> usize {
    usize::from(level).min(HARD_HARD_MAX_BIRTHDAY_TARGETS)
}

/// How many packets one side sends during a sweep, bounded by the deadline.
pub fn sweep_packet_count(targets: usize) -> usize {
    targets.min(sweep_steps())
}

/// The concrete sweep schedule for one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SweepSchedule {
    /// Interval between sweep packets.
    pub interval_ms: u64,
    /// How many packets to send before the sweep deadline.
    pub packet_count: usize,
}

impl SweepSchedule {
    /// Build the schedule for `targets` candidate destinations.
    pub fn for_targets(targets: usize) -> Self {
        Self {
            interval_ms: HARD_HARD_SWEEP_INTERVAL.as_millis() as u64,
            packet_count: sweep_packet_count(targets),
        }
    }

    /// Whether the sweep for this schedule is still running at `now_ms`.
    pub fn active_at(&self, start_ms: u64, now_ms: u64) -> bool {
        now_ms < start_ms.saturating_add(HARD_HARD_SWEEP_DEADLINE.as_millis() as u64)
    }
}

/// Keep the freshest eight ranked hypotheses, then cover the rest of the
/// generated window evenly (including its far edge), inside `cap`.
pub fn bounded_prediction_window(ports: &[u16], cap: usize) -> Vec<u16> {
    let mut seen = HashSet::new();
    let ports = ports
        .iter()
        .copied()
        .filter(|port| *port != 0 && seen.insert(*port))
        .collect::<Vec<_>>();
    if ports.len() <= cap {
        return ports;
    }
    if cap == 0 {
        return Vec::new();
    }
    let prefix = PRESERVED_PREDICTION_PREFIX
        .min(cap.saturating_sub(1))
        .max(1)
        .min(cap);
    let mut result = ports[..prefix].to_vec();
    let remaining = cap - prefix;
    for slot in 1..=remaining {
        let index = prefix - 1 + slot * (ports.len() - prefix) / remaining;
        result.push(ports[index]);
    }
    result
}

/// The responder's local send order for an agreed fixed-step window.
///
/// The initiator keeps its received order; alternate phases belong to fresh
/// socket generations, never retransmissions of already allocated mappings.
pub fn fixed_step_rendezvous_order(
    count: usize,
    responder: bool,
    alternate_phase: bool,
) -> Vec<usize> {
    let mut order = (0..count).collect::<Vec<_>>();
    if responder && count >= 3 {
        let end = count - usize::from(alternate_phase);
        order[1..end].reverse();
    }
    order
}

/// Validate the exact advertised windows before applying the local schedule.
///
/// No wire candidate is invented or removed. Returns `None` when either window
/// is not a complete fixed-step (or circular) sequence, so the caller retains
/// its old order. `local` is a shape reference only; the reordered set is
/// `remote`. Wired by the hard-sym responder sweep.
pub fn fixed_step_rendezvous_targets(
    local: &[SocketAddr],
    remote: &[SocketAddr],
    responder: bool,
    alternate_phase: bool,
) -> Option<Vec<SocketAddr>> {
    fn complete_window(endpoints: &[SocketAddr]) -> bool {
        let Some(first) = endpoints.first() else {
            return false;
        };
        let mut seen = HashSet::new();
        if endpoints.iter().any(|endpoint| {
            endpoint.ip() != first.ip() || endpoint.port() == 0 || !seen.insert(endpoint.port())
        }) {
            return false;
        }
        let deltas = endpoints
            .windows(2)
            .map(|pair| i32::from(pair[1].port()) - i32::from(pair[0].port()))
            .collect::<Vec<_>>();
        let Some(&min_delta) = deltas.iter().min() else {
            return false;
        };
        let Some(&max_delta) = deltas.iter().max() else {
            return false;
        };
        if min_delta == max_delta {
            return min_delta != 0;
        }
        let width = max_delta - min_delta;
        let (min_port, max_port) = endpoints
            .iter()
            .fold((first.port(), first.port()), |(min, max), endpoint| {
                (min.min(endpoint.port()), max.max(endpoint.port()))
            });
        min_delta < 0
            && max_delta > 0
            && min_delta != -max_delta
            && width <= 65_536
            && i32::from(max_port) - i32::from(min_port) < width
            && deltas
                .iter()
                .all(|delta| *delta == min_delta || *delta == max_delta)
    }
    if !(3..=96).contains(&local.len())
        || !(3..=96).contains(&remote.len())
        || !complete_window(local)
        || !complete_window(remote)
    {
        return None;
    }
    let common_width = local.len().min(remote.len());
    Some(
        fixed_step_rendezvous_order(common_width, responder, alternate_phase)
            .into_iter()
            .chain(common_width..remote.len())
            .map(|rank| remote[rank])
            .collect(),
    )
}

/// Predict the peer's allocation at the first scheduled send.
///
/// Rejects a stale batch. Wraps [`super::super::port_model::predict_ports`].
pub fn predict_for_rendezvous(
    model: &PortModel,
    last: u16,
    now_ms: u64,
    model_age_limit: Duration,
) -> Result<Vec<PredictionCandidate>, ModelRejection> {
    if !super::super::port_model::model_is_fresh(model, model_age_limit, now_ms) {
        return Err(ModelRejection::BatchStale);
    }
    let mut candidates = super::super::port_model::predict_ports(model, last);
    // A short, perfectly regular batch is evidence of stride, not of zero
    // competing allocations during the rendezvous wait. Spend the bounded
    // successor budget for scheduled fixed-step rendezvous.
    if let PortModelKind::FixedStep { step } = model.kind {
        let mut seen = candidates.iter().map(|c| c.port).collect::<HashSet<_>>();
        for distance in 1..=MAX_PREDICTED_PORTS {
            if candidates.len() >= MAX_PREDICTED_PORTS {
                break;
            }
            let port =
                super::super::port_model::modular_add(last, step.saturating_mul(distance as i16));
            if port != 0 && seen.insert(port) {
                candidates.push(PredictionCandidate {
                    port,
                    rank: candidates.len() as u8,
                    reason: PredictionReason::SuccessorWindow {
                        distance: (distance - 1) as u8,
                    },
                });
            }
        }
    }
    Ok(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn punch_window_classifies() {
        let now = 1_000_000;
        assert_eq!(punch_window(now, now + 500), HardHardPunchWindow::TooSoon);
        assert_eq!(punch_window(now, now + 3_000), HardHardPunchWindow::Usable);
        assert_eq!(
            punch_window(now, now + 20_000),
            HardHardPunchWindow::BeyondFreshLifetime
        );
        assert!(punch_window_is_usable(now, now + 3_000));
    }

    #[test]
    fn birthday_budget_is_bounded() {
        assert_eq!(birthday_budget(0), 0);
        assert_eq!(birthday_budget(100), 100);
        assert_eq!(birthday_budget(65_535), HARD_HARD_MAX_BIRTHDAY_TARGETS);
    }

    #[test]
    fn sweep_schedule_is_bounded_by_deadline() {
        let steps = sweep_steps();
        assert_eq!(steps, 150);
        assert_eq!(sweep_packet_count(10), 10);
        assert_eq!(sweep_packet_count(10_000), steps);
        let schedule = SweepSchedule::for_targets(10_000);
        assert_eq!(schedule.packet_count, steps);
        assert!(schedule.active_at(0, 1000));
        assert!(!schedule.active_at(0, 5000));
    }

    #[test]
    fn response_deadline_tolerance() {
        assert!(response_deadline_matches(1_000_000, 1_000_200));
        assert!(!response_deadline_matches(1_000_000, 1_001_000));
    }

    #[test]
    fn bounded_window_keeps_prefix_and_covers_far_edge() {
        let ports: Vec<u16> = (1..=100).collect();
        let window = bounded_prediction_window(&ports, 20);
        assert_eq!(window.len(), 20);
        assert_eq!(&window[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(*window.last().unwrap(), 100);
    }

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::new(1, 2, 3, 4), port))
    }

    #[test]
    fn fixed_step_order_reverses_responder_tail() {
        assert_eq!(
            fixed_step_rendezvous_order(5, false, false),
            vec![0, 1, 2, 3, 4]
        );
        // responder, count 5, no alternate: reverse 1..5
        assert_eq!(
            fixed_step_rendezvous_order(5, true, false),
            vec![0, 4, 3, 2, 1]
        );
        // alternate phase leaves the last element in place
        assert_eq!(
            fixed_step_rendezvous_order(5, true, true),
            vec![0, 3, 2, 1, 4]
        );
    }

    #[test]
    fn fixed_step_targets_accepts_regular_window() {
        let window: Vec<SocketAddr> = (0..6).map(|i| addr(40000 + i)).collect();
        let remote = fixed_step_rendezvous_targets(&window, &window, true, false);
        assert!(remote.is_some());
        let remote = remote.unwrap();
        assert_eq!(remote[0], addr(40000));
        assert_eq!(remote[1], addr(40005));
    }

    #[test]
    fn fixed_step_targets_rejects_irregular_window() {
        let window: Vec<SocketAddr> = [40000u16, 40002, 40005, 40009]
            .into_iter()
            .map(addr)
            .collect();
        assert!(fixed_step_rendezvous_targets(&window, &window, true, false).is_none());
    }
}
