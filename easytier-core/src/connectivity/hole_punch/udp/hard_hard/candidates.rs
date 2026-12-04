//! Hole-punch candidate collection and ordering.
//!
//! Ported from P2WLAN's `client/nat/src/ice/` candidate gathering: the
//! predictive punch needs an ordered, de-duplicated list of peer endpoints to
//! probe. EasyTier already obtains the peer's public IP(s) and predicted ports
//! over signaling; this module turns them into a bounded, priority-ordered
//! target list using the RFC 8445 pair-priority rule so the most likely mapping
//! is tried first and duplicates never waste probe budget.
//!
//! It is deliberately pure (no sockets, no async) so it can be unit-tested in
//! isolation.

use std::net::{IpAddr, SocketAddr};

/// Where a candidate address came from (RFC 8445 §5.1.1.1). The kind only
/// affects the local preference ordering here, not the wire.
///
/// Only `ServerReflexive` is produced by the current connector; the other
/// kinds are kept so the priority rule is a faithful port of P2WLAN's
/// `ice/gather` and can be exercised by a future host/relay gatherer.
///
/// Non-algorithm: the extra variants need an unported gatherer (governance/②
/// layer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[allow(dead_code)]
pub enum CandidateKind {
    /// A local interface address (rarely useful for a NATed peer).
    Host,
    /// A server-reflexive address (the classic STUN mapping).
    ServerReflexive,
    /// A peer-reflexive address (observed by the peer directly).
    PeerReflexive,
    /// A relayed address (last resort).
    Relay,
}

impl CandidateKind {
    /// Local preference, higher is better.
    pub fn local_preference(self) -> u16 {
        match self {
            CandidateKind::PeerReflexive => 65535,
            CandidateKind::ServerReflexive => 65534,
            CandidateKind::Host => 65533,
            CandidateKind::Relay => 0,
        }
    }
}

/// One peer endpoint to probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub addr: SocketAddr,
}

/// RFC 8445 §6.1.2.3 pair priority. `g` and `d` are the controlling/controlled
/// local+remote preferences; the caller passes two 16-bit preferences.
pub fn pair_priority(controlling: u16, controlled: u16) -> u64 {
    let g = u32::from(controlling.max(controlled));
    let d = u32::from(controlling.min(controlled));
    (u64::from(g.min(d)) << 32) + (2 * u64::from(g.max(d))) + u64::from(g > d)
}

/// De-duplicate candidates by address, keeping the highest-preference kind, then
/// sort most-likely first (kind preference, then address for determinism).
///
/// The result is bounded so a malicious or buggy peer cannot make us probe an
/// unbounded set.
pub fn order_and_dedup(mut candidates: Vec<Candidate>, cap: usize) -> Vec<Candidate> {
    // Keep the best kind seen for each address.
    candidates.sort_by(|a, b| {
        a.addr
            .to_string()
            .cmp(&b.addr.to_string())
            .then_with(|| b.kind.local_preference().cmp(&a.kind.local_preference()))
    });
    candidates.dedup_by(|a, b| a.addr == b.addr);

    let mut ordered = candidates;
    // Most-likely first. Each candidate's own pair priority is computed from
    // its two local preferences (a deterministic score), so the RFC 8445 rule
    // drives the order; tie-break by kind preference then address.
    ordered.sort_by(|a, b| {
        let pa = pair_priority(a.kind.local_preference(), a.kind.local_preference());
        let pb = pair_priority(b.kind.local_preference(), b.kind.local_preference());
        pb.cmp(&pa)
            .then_with(|| b.kind.local_preference().cmp(&a.kind.local_preference()))
            .then_with(|| a.addr.to_string().cmp(&b.addr.to_string()))
    });
    ordered.truncate(cap);
    ordered
}

/// Build the ordered target list from a peer's advertised public IP and its
/// predicted fresh ports (the shape EasyTier signaling already provides).
pub fn targets_from_ports(
    public_ip: IpAddr,
    ports: impl IntoIterator<Item = u16>,
    kind: CandidateKind,
    cap: usize,
) -> Vec<SocketAddr> {
    let candidates = ports
        .into_iter()
        .filter(|port| *port != 0)
        .map(|port| Candidate {
            kind,
            addr: SocketAddr::new(public_ip, port),
        })
        .collect();
    order_and_dedup(candidates, cap)
        .into_iter()
        .map(|candidate| candidate.addr)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip() -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4))
    }

    #[test]
    fn pair_priority_orders_by_min_then_max() {
        // g=d=100 -> 100<<32 + 200 + 0
        assert_eq!(pair_priority(100, 100), (100u64 << 32) + 200);
        // higher min wins.
        assert!(pair_priority(200, 100) > pair_priority(100, 100));
        // same min, higher max wins.
        assert!(pair_priority(100, 200) > pair_priority(100, 100));
        // g>d adds the +1 tie-break.
        assert_eq!(pair_priority(1, 0) % 2, 1);
    }

    #[test]
    fn dedup_keeps_highest_preference_kind() {
        let addr = SocketAddr::new(ip(), 40000);
        let out = order_and_dedup(
            vec![
                Candidate {
                    kind: CandidateKind::Relay,
                    addr,
                },
                Candidate {
                    kind: CandidateKind::PeerReflexive,
                    addr,
                },
            ],
            100,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, CandidateKind::PeerReflexive);
    }

    #[test]
    fn orders_most_likely_first_and_caps() {
        let out = order_and_dedup(
            vec![
                Candidate {
                    kind: CandidateKind::Relay,
                    addr: SocketAddr::new(ip(), 1),
                },
                Candidate {
                    kind: CandidateKind::ServerReflexive,
                    addr: SocketAddr::new(ip(), 2),
                },
                Candidate {
                    kind: CandidateKind::PeerReflexive,
                    addr: SocketAddr::new(ip(), 3),
                },
            ],
            2,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].kind, CandidateKind::PeerReflexive);
        assert_eq!(out[1].kind, CandidateKind::ServerReflexive);
    }

    #[test]
    fn targets_from_ports_dedups_zero_and_caps() {
        let out = targets_from_ports(
            ip(),
            [0, 40000, 40001, 40001, 40002],
            CandidateKind::ServerReflexive,
            2,
        );
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|addr| addr.port() != 0));
    }
}
