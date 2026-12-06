//! Bounded Hard↔Hard birthday-window candidate generation.
//!
//! Ported function-for-function from P2WLAN's `client/daemon/src/udp/birthday_plan.rs`.
//! The daemon version is woven into its dynamic-socket machinery; the reusable
//! core is the *plan*: which ports to probe, on how many sockets, spread over
//! how many waves, and what the resulting packet budget is.
//!
//! Birthday is the fallback strategy when neither side can predict the peer's
//! allocation (see [`super::wire::HardHardProbeStrategy`]). It does not try to
//! be clever: it picks a bounded pseudo-random window over the UDP port ring
//! using a token-scoped stride, so two independent endpoints cover enough of
//! the space that their windows collide with usable probability.
//!
//! Observed (STUN-measured) ports are always placed first: they are the
//! highest-probability hits because the NAT demonstrably allocated them.
//!
//! The sweep plan that consumes these functions is wired into `sym_to_sym` by
//! the P5 step of `2026-12-06-hard-symmetric-design.md`. Until then this module
//! is the fully-tested plan layer on its own, so its public surface has no
//! production caller yet. The allowance is removed in P5.

#![allow(dead_code)]

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

/// Delay between birthday waves.
pub const HARD_HARD_BIRTHDAY_WAVE_INTERVAL: Duration = Duration::from_millis(20);

/// Number of waves a multi-socket birthday plan runs.
pub const HARD_HARD_BIRTHDAY_WAVES: usize = 2;

/// How long to keep polling for replies after the last candidate is sent.
///
/// The window is doused first and collected second (see `run_birthday_window`):
/// a symmetric NAT only answers on the socket whose mapping the peer hit, so
/// the reply cannot be observed while the sweep is still being sent. Measured
/// in nat-sim, the first reply can arrive ~3s after the last send, so this must
/// cover that latency. The value is generous because the punch task itself is
/// bounded by the outer `run_bounded_send` deadline and the permit TTL; a
/// shorter window measurably missed every reply in nat-sim.
pub const BIRTHDAY_COLLECT_DELAY_MS: u64 = 12_000;

/// Absolute cap on a birthday window, independent of any caller input.
pub const HARD_HARD_BIRTHDAY_MAX_LEVEL: usize = 256;

/// Which shape a window is being punched in.
///
/// `Scatter` is the birthday window; `FixedAnchor` hammers one agreed anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardHardWindowStrategy {
    /// Spread candidates across the port ring (birthday).
    Scatter,
    /// Hammer one agreed anchor endpoint.
    FixedAnchor,
}

/// Generate a bounded, token-scoped birthday window.
///
/// Deliberately uses a permutation stride over the UDP port ring and stops at
/// the negotiated level; it never enumerates the full 65,535-port space.
///
/// `level` is clamped first: a zero level must not fall through the
/// observed-port loop and silently grow a window.
pub fn hard_hard_birthday_candidates(
    public_ip: IpAddr,
    observed_ports: &[u16],
    level: usize,
    session_token: &str,
) -> Vec<SocketAddr> {
    let level = level.min(HARD_HARD_BIRTHDAY_MAX_LEVEL);
    if level == 0 {
        return Vec::new();
    }
    // FNV-1a over (public ip, session token). Both ends derive their windows
    // independently, yet deterministically for a given session.
    let mut seed = 0xcbf2_9ce4_8422_2325u64;
    for byte in public_ip.to_string().bytes().chain(session_token.bytes()) {
        seed ^= u64::from(byte);
        seed = seed.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // 65535 = 3 * 5 * 17 * 257: odd is not sufficient for a permutation.
    // A coprime stride visits every nonzero port once before repeating.
    let modulus = u64::from(u16::MAX);
    let stride = birthday_permutation_stride(seed);
    let mut candidates = Vec::with_capacity(level);
    let mut seen = HashSet::new();
    // Measured allocations first: the highest-probability hits.
    for port in observed_ports.iter().take(HARD_HARD_BIRTHDAY_MAX_LEVEL) {
        if *port != 0 && seen.insert(*port) {
            candidates.push(SocketAddr::new(public_ip, *port));
            if candidates.len() == level {
                return candidates;
            }
        }
    }
    let origin = seed % modulus;
    // At most `seen.len()` permutation entries can duplicate observed ports;
    // these many visits therefore fill the window, without a full-ring scan.
    for index in 0..level + seen.len() {
        let port = ((origin + (index as u64).saturating_mul(stride)) % modulus + 1) as u16;
        if seen.insert(port) {
            candidates.push(SocketAddr::new(public_ip, port));
            if candidates.len() == level {
                break;
            }
        }
    }
    candidates
}

/// Pick a stride coprime with 65_535 so it permutes the whole port ring.
pub fn birthday_permutation_stride(seed: u64) -> u64 {
    let mut stride = seed % 65_534 + 1;
    for _ in 0..32 {
        if [3, 5, 17, 257]
            .into_iter()
            .all(|factor| !stride.is_multiple_of(factor))
        {
            return stride;
        }
        stride = stride % 65_534 + 1;
    }
    // A fixed bound on stride selection, even if the ring changes later.
    1
}

/// How many sockets a window of `level` candidates needs.
pub fn hard_hard_birthday_socket_count(level: usize) -> usize {
    match level {
        0..=64 => 2,
        65..=128 => 4,
        _ => 8,
    }
}

/// Downgrade a requested `(level, socket_count)` plan to what is available.
///
/// Returns `None` when fewer than two sockets can be attached: a one-socket
/// birthday window has no spread and cannot satisfy the wave plan.
pub fn hard_hard_birthday_capacity_plan(
    requested_level: usize,
    attached_socket_count: usize,
) -> Option<(usize, usize)> {
    let requested_level = match requested_level {
        0..=64 => 64,
        65..=128 => 128,
        _ => 256,
    };
    let requested_socket_count = hard_hard_birthday_socket_count(requested_level);
    let available_socket_count = if attached_socket_count >= 8 {
        8
    } else if attached_socket_count >= 4 {
        4
    } else if attached_socket_count >= 2 {
        2
    } else {
        return None;
    };
    let actual_socket_count = available_socket_count.min(requested_socket_count);
    let actual_level = match actual_socket_count {
        2 => 64,
        4 => 128,
        8 => 256,
        _ => return None,
    };
    Some((actual_level, actual_socket_count))
}

/// One socket the birthday scheduler may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardHardSocketSnapshot {
    pub socket_index: usize,
    pub attached: bool,
    pub usable: bool,
}

/// The exact socket list a birthday plan is allowed to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BirthdaySocketPlan {
    pub requested_socket_count: usize,
    pub attached_socket_count: usize,
    pub usable_socket_count: usize,
    pub unavailable_socket_count: usize,
    pub usable_socket_indices: Vec<usize>,
}

/// Convert the exact session socket snapshot into the only socket list the
/// birthday scheduler is allowed to use.
///
/// Deliberately has no pool lookup or "best effort" substitution: a missing
/// requested member stays unavailable and lowers the wave plan. Replacing it
/// with a pool socket would punch from a mapping the peer was never told about.
pub fn hard_hard_birthday_socket_plan(
    requested_level: usize,
    snapshot: Vec<HardHardSocketSnapshot>,
) -> BirthdaySocketPlan {
    let requested_socket_count = hard_hard_birthday_socket_count(requested_level);
    let attached_socket_count = snapshot.iter().filter(|entry| entry.attached).count();
    let usable_socket_indices = snapshot
        .into_iter()
        .filter(|entry| entry.usable)
        .map(|entry| entry.socket_index)
        .collect::<Vec<_>>();
    let usable_socket_count = usable_socket_indices.len();
    BirthdaySocketPlan {
        requested_socket_count,
        attached_socket_count,
        usable_socket_count,
        unavailable_socket_count: requested_socket_count.saturating_sub(usable_socket_count),
        usable_socket_indices,
    }
}

/// How many waves a plan with `socket_count` usable sockets runs.
pub fn hard_hard_birthday_wave_count(socket_count: usize) -> usize {
    match socket_count {
        0 => 0,
        1 => 1,
        _ => HARD_HARD_BIRTHDAY_WAVES,
    }
}

/// Total packets a full birthday sweep will send.
pub fn hard_hard_birthday_packets_planned(socket_count: usize, target_count: usize) -> usize {
    target_count.saturating_mul(hard_hard_birthday_wave_count(socket_count))
}

/// Split `targets` round-robin across `socket_count` sockets for one wave.
///
/// Round-robin (rather than a contiguous split) keeps every socket's share
/// equally spread over the port ring, which is what makes the collision maths
/// hold for each socket independently.
pub fn hard_hard_birthday_wave_assignments(
    socket_count: usize,
    targets: Vec<SocketAddr>,
    _wave: usize,
) -> Vec<Vec<SocketAddr>> {
    if socket_count == 0 {
        return Vec::new();
    }
    let mut assignments = vec![Vec::new(); socket_count];
    for (index, target) in targets.into_iter().enumerate() {
        assignments[index % socket_count].push(target);
    }
    assignments
}

/// Give every socket the same single anchor endpoint (fixed-anchor strategy).
///
/// Rejects an unsupported socket count or a zero-port anchor: those would make
/// the plan advertise a window it cannot actually sweep.
pub fn hard_hard_fixed_anchor_wave_assignments(
    socket_count: usize,
    anchor: SocketAddr,
) -> Vec<Vec<SocketAddr>> {
    if !matches!(socket_count, 2 | 4 | 8) || anchor.port() == 0 {
        return Vec::new();
    }
    vec![vec![anchor]; socket_count]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip() -> IpAddr {
        IpAddr::from([203, 0, 113, 7])
    }

    #[test]
    fn level_zero_yields_no_window() {
        // A zero level must not fall through the observed-port loop and grow.
        assert!(hard_hard_birthday_candidates(ip(), &[1000, 1001], 0, "tok").is_empty());
    }

    #[test]
    fn window_respects_level_and_has_no_duplicates() {
        for level in [1usize, 2, 64, 65, 128, 129, 256, 9999] {
            let window = hard_hard_birthday_candidates(ip(), &[], level, "token");
            let expected = level.min(HARD_HARD_BIRTHDAY_MAX_LEVEL);
            assert_eq!(window.len(), expected, "level={level}");
            let unique: HashSet<_> = window.iter().collect();
            assert_eq!(unique.len(), expected, "duplicates at level={level}");
            assert!(window.iter().all(|addr| addr.port() != 0));
        }
    }

    #[test]
    fn observed_ports_come_first() {
        let observed = [40001u16, 40002, 40003];
        let window = hard_hard_birthday_candidates(ip(), &observed, 8, "token");
        let ports: Vec<u16> = window.iter().map(|a| a.port()).collect();
        assert_eq!(&ports[..3], &observed);
        // The remainder is filled from the ring, so the window is still full.
        assert_eq!(ports.len(), 8);
    }

    #[test]
    fn observed_ports_that_duplicate_are_deduped() {
        let window = hard_hard_birthday_candidates(ip(), &[40001, 40001, 40001], 4, "tok");
        let ports: Vec<u16> = window.iter().map(|a| a.port()).collect();
        assert_eq!(ports.len(), 4);
        assert_eq!(ports.iter().filter(|p| **p == 40001).count(), 1);
    }

    #[test]
    fn window_is_deterministic_per_token() {
        let a = hard_hard_birthday_candidates(ip(), &[], 32, "alpha");
        let b = hard_hard_birthday_candidates(ip(), &[], 32, "alpha");
        let c = hard_hard_birthday_candidates(ip(), &[], 32, "beta");
        assert_eq!(a, b, "same token must reproduce the same window");
        assert_ne!(a, c, "a different token must produce a different window");
    }

    #[test]
    fn stride_is_coprime_with_the_ring() {
        // Any returned stride must share no factor with 65535, otherwise the
        // "visit every port once" property breaks.
        for seed in [0u64, 1, 42, u64::MAX, 0xdead_beef] {
            let stride = birthday_permutation_stride(seed);
            assert!((1..=65_534).contains(&stride), "stride out of range");
            for factor in [3u64, 5, 17, 257] {
                assert!(
                    !stride.is_multiple_of(factor),
                    "stride {stride} shares factor {factor} with 65535"
                );
            }
        }
    }

    #[test]
    fn socket_count_steps_by_level() {
        assert_eq!(hard_hard_birthday_socket_count(0), 2);
        assert_eq!(hard_hard_birthday_socket_count(1), 2);
        assert_eq!(hard_hard_birthday_socket_count(64), 2);
        assert_eq!(hard_hard_birthday_socket_count(65), 4);
        assert_eq!(hard_hard_birthday_socket_count(128), 4);
        assert_eq!(hard_hard_birthday_socket_count(129), 8);
        assert_eq!(hard_hard_birthday_socket_count(256), 8);
        assert_eq!(hard_hard_birthday_socket_count(9999), 8);
    }

    #[test]
    fn capacity_downgrades_instead_of_failing() {
        // Too few sockets to run a birthday window at all.
        assert_eq!(hard_hard_birthday_capacity_plan(256, 0), None);
        assert_eq!(hard_hard_birthday_capacity_plan(256, 1), None);
        // Available sockets cap both the socket count and the level.
        assert_eq!(hard_hard_birthday_capacity_plan(256, 2), Some((64, 2)));
        assert_eq!(hard_hard_birthday_capacity_plan(256, 4), Some((128, 4)));
        assert_eq!(hard_hard_birthday_capacity_plan(256, 8), Some((256, 8)));
        // A small request is not upgraded by spare sockets.
        assert_eq!(hard_hard_birthday_capacity_plan(64, 8), Some((64, 2)));
    }

    #[test]
    fn wave_count_matches_socket_count() {
        assert_eq!(hard_hard_birthday_wave_count(0), 0);
        assert_eq!(hard_hard_birthday_wave_count(1), 1);
        assert_eq!(hard_hard_birthday_wave_count(2), HARD_HARD_BIRTHDAY_WAVES);
        assert_eq!(hard_hard_birthday_wave_count(8), HARD_HARD_BIRTHDAY_WAVES);
    }

    #[test]
    fn packets_planned_multiplies_targets_by_waves() {
        assert_eq!(hard_hard_birthday_packets_planned(0, 256), 0);
        assert_eq!(hard_hard_birthday_packets_planned(2, 256), 512);
        assert_eq!(hard_hard_birthday_packets_planned(8, 64), 128);
    }

    #[test]
    fn wave_assignments_are_round_robin() {
        let targets: Vec<SocketAddr> = (0..7)
            .map(|i| SocketAddr::from(([203, 0, 113, 7], 40000 + i as u16)))
            .collect();
        let assignments = hard_hard_birthday_wave_assignments(3, targets.clone(), 0);
        assert_eq!(assignments.len(), 3);
        let sizes: Vec<usize> = assignments.iter().map(Vec::len).collect();
        assert_eq!(sizes, vec![3, 2, 2]);
        // Round-robin: socket 0 gets indices 0,3,6.
        assert_eq!(assignments[0][0].port(), targets[0].port());
        assert_eq!(assignments[0][1].port(), targets[3].port());
        assert_eq!(assignments[0][2].port(), targets[6].port());
        // Every target is assigned exactly once.
        let total: usize = sizes.iter().sum();
        assert_eq!(total, targets.len());
    }

    #[test]
    fn wave_assignments_reject_zero_sockets() {
        let targets = vec![SocketAddr::from(([203, 0, 113, 7], 40000))];
        assert!(hard_hard_birthday_wave_assignments(0, targets, 0).is_empty());
    }

    #[test]
    fn socket_plan_drops_unusable_members() {
        let plan = hard_hard_birthday_socket_plan(
            256,
            vec![
                HardHardSocketSnapshot {
                    socket_index: 3,
                    attached: true,
                    usable: true,
                },
                HardHardSocketSnapshot {
                    socket_index: 4,
                    attached: true,
                    usable: false,
                },
                HardHardSocketSnapshot {
                    socket_index: 5,
                    attached: false,
                    usable: false,
                },
            ],
        );
        assert_eq!(plan.requested_socket_count, 8);
        assert_eq!(plan.attached_socket_count, 2);
        assert_eq!(plan.usable_socket_indices, vec![3]);
        assert_eq!(plan.usable_socket_count, 1);
        assert_eq!(plan.unavailable_socket_count, 7);
    }

    #[test]
    fn fixed_anchor_requires_a_supported_socket_count_and_port() {
        let anchor = SocketAddr::from(([203, 0, 113, 7], 40000));
        assert_eq!(hard_hard_fixed_anchor_wave_assignments(2, anchor).len(), 2);
        assert_eq!(hard_hard_fixed_anchor_wave_assignments(8, anchor).len(), 8);
        // Unsupported socket counts and a zero port must be rejected.
        assert!(hard_hard_fixed_anchor_wave_assignments(3, anchor).is_empty());
        assert!(hard_hard_fixed_anchor_wave_assignments(1, anchor).is_empty());
        let zero = SocketAddr::from(([203, 0, 113, 7], 0));
        assert!(hard_hard_fixed_anchor_wave_assignments(2, zero).is_empty());
    }
}
