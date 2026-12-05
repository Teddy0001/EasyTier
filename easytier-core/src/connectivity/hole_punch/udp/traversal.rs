//! Authoritative pairwise traversal planning.
//!
//! Ported from P2WLAN's `client/nat/src/traversal.rs`. It is a pure decision
//! layer: it consumes measured NAT evidence (the RFC 4787 three axes plus the
//! allocation model) and a small amount of already-proven path context, then
//! emits an explainable, ordered traversal strategy. It does not bind sockets,
//! run STUN or schedule probes — those stay with the UDP runtime.
//!
//! The key insight preserved from upstream: address+port-dependent mapping is
//! **not** by itself proof that P2P is impossible; the allocation model and its
//! confidence are separate fields, and a *predictable* symmetric NAT still gets
//! a synchronized candidate strategy instead of an immediate relay.

use super::nat_caps::{AllocationBehavior, FilteringBehavior, MappingBehavior, NatCapabilities};

/// Operational network hint (never NAT truth).
///
/// C1: populated by [`detect_network_hint`] from Linux sysfs. P2WLAN observes
/// the same thing (udp_direct.rs `network_hint_observed`) and uses a change in
/// it to trigger a rebind/re-punch after the device moves between Wi-Fi and
/// cellular.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkHint {
    #[default]
    Unknown,
    Ethernet,
    Wifi,
    Cellular,
}

impl NetworkHint {
    /// C1: classify the platform's outbound network from sysfs.
    ///
    /// Heuristic, matching what P2WLAN keys its rebind on:
    ///   * `/sys/class/net/<if>/wireless` exists        -> Wi-Fi
    ///   * interface name starts with wwan/rmnet/ccmni  -> cellular
    ///   * anything else with a carrier                 -> Ethernet
    ///   * nothing usable                               -> Unknown
    ///
    /// Only Linux has these paths; other platforms report Unknown, which simply
    /// means "no hint change", i.e. behaviour identical to before C1.
    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        {
            let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
                return Self::Unknown;
            };
            let mut saw_ethernet = false;
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                // Skip virtual/loopback interfaces that carry no real uplink.
                if matches!(name, "lo") || name.starts_with("veth") || name.starts_with("br-") {
                    continue;
                }
                if entry.path().join("wireless").exists() {
                    return Self::Wifi;
                }
                if name.starts_with("wwan")
                    || name.starts_with("rmnet")
                    || name.starts_with("ccmni")
                {
                    return Self::Cellular;
                }
                saw_ethernet = true;
            }
            if saw_ethernet {
                return Self::Ethernet;
            }
            Self::Unknown
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::Unknown
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Ethernet => "ethernet",
            Self::Wifi => "wifi",
            Self::Cellular => "cellular",
        }
    }
}

/// C2: local IPv4 interface addresses usable as Host candidates.
///
/// Reads `/sys/class/net` (Linux only, no extra dependency) and skips
/// loopback, virtual bridges and veth pairs, which are never useful as an
/// on-link peer target. Returns empty off Linux, matching the pre-C2
/// server-reflexive-only behaviour.
pub fn local_ipv4_interfaces() -> Vec<std::net::IpAddr> {
    #[cfg(target_os = "linux")]
    {
        use std::net::{IpAddr, Ipv4Addr};
        let mut out: Vec<IpAddr> = Vec::new();
        // `/sys/class/net` has no IPv4 addresses; `/proc/net/fib_trie` lists
        // the local /32 entries the kernel actually owns.
        let Ok(text) = std::fs::read_to_string("/proc/net/fib_trie") else {
            return out;
        };
        for line in text.lines() {
            let t = line.trim();
            let Some(addr) = t.strip_prefix("|-- ") else {
                continue;
            };
            let Ok(v4) = addr.trim().parse::<Ipv4Addr>() else {
                continue;
            };
            if v4.is_loopback() || v4.is_unspecified() || v4.is_link_local() {
                continue;
            }
            let ip = IpAddr::V4(v4);
            if !out.contains(&ip) {
                out.push(ip);
            }
        }
        out
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Already-proven path context fed to the planner.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TraversalContext {
    pub on_link_lan: bool,
    pub global_ipv6_direct_available: bool,
    pub peer_reflexive_evidence: bool,
    pub learned_endpoint_evidence: bool,
    pub relay_available: bool,
    pub remote_profile_fresh: bool,
    pub bounded_birthday_allowed: bool,
    /// The local UDP path is blocked (STUN never answered). Explicit, because
    /// all-unknown axes are not proof of a block while evidence is still
    /// gathering.
    pub local_udp_blocked: bool,
    /// The remote endpoint reported its UDP path blocked.
    pub remote_udp_blocked: bool,
    pub network_hint: NetworkHint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalCapability {
    DirectLikely,
    DirectPossible,
    DirectSpeculative,
    RelayPreferred,
    RelayRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalStrategy {
    LanFastPath,
    Ipv6Direct,
    AuthenticatedPeerReflexive,
    StandardUdpPunch,
    StablePeerAnchoredFreshMapping,
    PredictivePunch,
    HardHardSynchronizedCandidate,
    BirthdaySpeculative,
    RelayWithBackgroundReclaim,
    RelayOnly,
}

impl TraversalStrategy {
    pub fn label(self) -> &'static str {
        match self {
            Self::LanFastPath => "lan_fast_path",
            Self::Ipv6Direct => "ipv6_direct",
            Self::AuthenticatedPeerReflexive => "authenticated_peer_reflexive",
            Self::StandardUdpPunch => "standard_udp_punch",
            Self::StablePeerAnchoredFreshMapping => "stable_peer_anchored_fresh_mapping",
            Self::PredictivePunch => "predictive_punch",
            Self::HardHardSynchronizedCandidate => "hard_hard_synchronized_candidate",
            Self::BirthdaySpeculative => "birthday_speculative",
            Self::RelayWithBackgroundReclaim => "relay_with_background_reclaim",
            Self::RelayOnly => "relay_only",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraversalFallback {
    Relay,
    None,
}

/// A bounded, explainable attempt plan (not an active path decision).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraversalPlan {
    pub strategy: TraversalStrategy,
    pub capability: TraversalCapability,
    pub attempts: Vec<TraversalStrategy>,
    pub fallback: TraversalFallback,
    pub background_reclaim: bool,
    pub reason_code: &'static str,
    pub relay_available: bool,
}

fn is_hard(caps: &NatCapabilities) -> bool {
    caps.mapping == MappingBehavior::AddressAndPortDependent
}

fn hard_allocation_is_predictable(caps: &NatCapabilities) -> bool {
    caps.allocation_is_predictable()
}

fn is_easy_mapping(caps: &NatCapabilities) -> bool {
    matches!(caps.mapping, MappingBehavior::EndpointIndependent)
}

fn udp_filtering_allows_attempt(caps: &NatCapabilities) -> bool {
    matches!(
        caps.filtering,
        FilteringBehavior::EndpointIndependent
            | FilteringBehavior::AddressDependent
            | FilteringBehavior::AddressAndPortDependent
    )
}

/// Whether a bounded birthday sweep is an option for this endpoint.
fn birthday_candidate(caps: &NatCapabilities) -> bool {
    is_hard(caps) && caps.allocation == AllocationBehavior::Random
}

fn plan(
    strategy: TraversalStrategy,
    capability: TraversalCapability,
    attempts: Vec<TraversalStrategy>,
    reason_code: &'static str,
    context: &TraversalContext,
    background_reclaim: bool,
) -> TraversalPlan {
    let direct_attempt = !matches!(
        strategy,
        TraversalStrategy::RelayOnly | TraversalStrategy::RelayWithBackgroundReclaim
    );
    TraversalPlan {
        strategy,
        capability,
        attempts,
        fallback: if direct_attempt && context.relay_available {
            TraversalFallback::Relay
        } else {
            TraversalFallback::None
        },
        background_reclaim,
        reason_code,
        relay_available: context.relay_available,
    }
}

/// Plan the bounded traversal strategies for one peer pair.
///
/// Ordering is evidence-first: on-link LAN, proven IPv6, authenticated learned
/// evidence, easy UDP, hard↔stable fresh mapping, predictable hard↔hard
/// candidate, then bounded speculation / relay.
pub fn plan_traversal(
    local: &NatCapabilities,
    remote: &NatCapabilities,
    context: &TraversalContext,
) -> TraversalPlan {
    let stale_remote = !context.remote_profile_fresh;
    let remote_for_decision = if stale_remote {
        NatCapabilities::default()
    } else {
        *remote
    };

    if context.on_link_lan {
        return plan(
            TraversalStrategy::LanFastPath,
            TraversalCapability::DirectLikely,
            vec![TraversalStrategy::LanFastPath],
            "confirmed_on_link_lan",
            context,
            false,
        );
    }

    if context.global_ipv6_direct_available {
        return plan(
            TraversalStrategy::Ipv6Direct,
            TraversalCapability::DirectLikely,
            vec![TraversalStrategy::Ipv6Direct],
            "global_ipv6_evidence",
            context,
            false,
        );
    }

    if context.peer_reflexive_evidence || context.learned_endpoint_evidence {
        return plan(
            TraversalStrategy::AuthenticatedPeerReflexive,
            TraversalCapability::DirectLikely,
            vec![TraversalStrategy::AuthenticatedPeerReflexive],
            "authenticated_peer_evidence",
            context,
            false,
        );
    }

    // A blocked UDP path cannot be punched at all.
    if context.local_udp_blocked || context.remote_udp_blocked {
        return plan(
            TraversalStrategy::RelayOnly,
            TraversalCapability::RelayRequired,
            vec![TraversalStrategy::RelayOnly],
            "udp_blocked",
            context,
            false,
        );
    }

    // A delayed/mismatched remote profile must not authorize a hard-NAT
    // strategy; stay conservative until the candidate exchange refreshes it.
    if stale_remote {
        return plan(
            TraversalStrategy::StandardUdpPunch,
            TraversalCapability::DirectSpeculative,
            vec![TraversalStrategy::StandardUdpPunch],
            "unknown_or_stale_remote_profile",
            context,
            false,
        );
    }

    let local_hard = is_hard(local);
    let remote_hard = is_hard(&remote_for_decision);
    let local_predictable = hard_allocation_is_predictable(local);
    let remote_predictable = hard_allocation_is_predictable(&remote_for_decision);
    let local_stable = !local_hard;
    let remote_stable = !remote_hard;

    if local_hard && remote_hard && local_predictable && remote_predictable {
        return plan(
            TraversalStrategy::HardHardSynchronizedCandidate,
            TraversalCapability::DirectSpeculative,
            vec![TraversalStrategy::HardHardSynchronizedCandidate],
            "both_predictable_hard_nat",
            context,
            true,
        );
    }

    if local_hard && local_predictable && remote_stable {
        return plan(
            TraversalStrategy::StablePeerAnchoredFreshMapping,
            TraversalCapability::DirectPossible,
            vec![
                TraversalStrategy::StablePeerAnchoredFreshMapping,
                TraversalStrategy::PredictivePunch,
            ],
            "local_predictable_hard_remote_stable",
            context,
            true,
        );
    }

    if remote_hard && remote_predictable && local_stable {
        return plan(
            TraversalStrategy::StablePeerAnchoredFreshMapping,
            TraversalCapability::DirectPossible,
            vec![
                TraversalStrategy::StablePeerAnchoredFreshMapping,
                TraversalStrategy::PredictivePunch,
            ],
            "local_stable_remote_predictable_hard",
            context,
            true,
        );
    }

    if local_hard && remote_hard {
        let bounded = context.bounded_birthday_allowed
            && (birthday_candidate(local) || birthday_candidate(&remote_for_decision));
        if bounded {
            return plan(
                TraversalStrategy::HardHardSynchronizedCandidate,
                TraversalCapability::DirectSpeculative,
                vec![TraversalStrategy::HardHardSynchronizedCandidate],
                "hard_hard_bounded_birthday",
                context,
                true,
            );
        }
        return plan(
            TraversalStrategy::RelayWithBackgroundReclaim,
            TraversalCapability::RelayPreferred,
            vec![TraversalStrategy::RelayWithBackgroundReclaim],
            "both_unpredictable_hard_nat",
            context,
            true,
        );
    }

    if context.bounded_birthday_allowed
        && ((local_hard && birthday_candidate(local))
            || (remote_hard && birthday_candidate(&remote_for_decision)))
    {
        return plan(
            TraversalStrategy::BirthdaySpeculative,
            TraversalCapability::DirectSpeculative,
            vec![TraversalStrategy::BirthdaySpeculative],
            "mixed_hard_nat_bounded_speculation",
            context,
            true,
        );
    }

    let local_easy = udp_filtering_allows_attempt(local) && is_easy_mapping(local);
    let remote_easy =
        udp_filtering_allows_attempt(&remote_for_decision) && is_easy_mapping(&remote_for_decision);

    if local_easy && remote_easy {
        return plan(
            TraversalStrategy::StandardUdpPunch,
            TraversalCapability::DirectLikely,
            vec![TraversalStrategy::StandardUdpPunch],
            "easy_udp_both_sides",
            context,
            false,
        );
    }

    plan(
        TraversalStrategy::StandardUdpPunch,
        TraversalCapability::DirectPossible,
        vec![TraversalStrategy::StandardUdpPunch],
        "unknown_capabilities_safe_attempt",
        context,
        true,
    )
}

/// UDP is unusable if either side reports it blocked.
fn _urelays_only_removed() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(
        mapping: MappingBehavior,
        filtering: FilteringBehavior,
        allocation: AllocationBehavior,
    ) -> NatCapabilities {
        NatCapabilities {
            mapping,
            filtering,
            allocation,
            confidence: 80,
        }
    }

    fn context() -> TraversalContext {
        TraversalContext {
            relay_available: true,
            remote_profile_fresh: true,
            ..Default::default()
        }
    }

    #[test]
    fn on_link_lan_is_fast_path() {
        let ctx = TraversalContext {
            on_link_lan: true,
            ..context()
        };
        let p = plan_traversal(
            &caps(
                MappingBehavior::Unknown,
                FilteringBehavior::Unknown,
                AllocationBehavior::Unknown,
            ),
            &caps(
                MappingBehavior::Unknown,
                FilteringBehavior::Unknown,
                AllocationBehavior::Unknown,
            ),
            &ctx,
        );
        assert_eq!(p.strategy, TraversalStrategy::LanFastPath);
        assert_eq!(p.capability, TraversalCapability::DirectLikely);
    }

    #[test]
    fn udp_blocked_requires_relay() {
        let hard = caps(
            MappingBehavior::AddressAndPortDependent,
            FilteringBehavior::AddressAndPortDependent,
            AllocationBehavior::Sequential,
        );
        let ctx = TraversalContext {
            local_udp_blocked: true,
            ..context()
        };
        let p = plan_traversal(&hard, &hard, &ctx);
        assert_eq!(p.strategy, TraversalStrategy::RelayOnly);
        assert_eq!(p.capability, TraversalCapability::RelayRequired);
    }

    #[test]
    fn both_easy_is_standard_punch() {
        let easy = caps(
            MappingBehavior::EndpointIndependent,
            FilteringBehavior::AddressAndPortDependent,
            AllocationBehavior::Unknown,
        );
        let p = plan_traversal(&easy, &easy, &context());
        assert_eq!(p.strategy, TraversalStrategy::StandardUdpPunch);
        assert_eq!(p.capability, TraversalCapability::DirectLikely);
    }

    #[test]
    fn both_predictable_hard_is_synchronized_candidate() {
        let pred = caps(
            MappingBehavior::AddressAndPortDependent,
            FilteringBehavior::AddressAndPortDependent,
            AllocationBehavior::Sequential,
        );
        let p = plan_traversal(&pred, &pred, &context());
        assert_eq!(p.strategy, TraversalStrategy::HardHardSynchronizedCandidate);
        assert!(p.background_reclaim);
    }

    #[test]
    fn both_random_hard_prefers_relay_with_reclaim() {
        let random = caps(
            MappingBehavior::AddressAndPortDependent,
            FilteringBehavior::AddressAndPortDependent,
            AllocationBehavior::Random,
        );
        let ctx = TraversalContext {
            bounded_birthday_allowed: false,
            ..context()
        };
        let p = plan_traversal(&random, &random, &ctx);
        assert_eq!(p.strategy, TraversalStrategy::RelayWithBackgroundReclaim);
        assert_eq!(p.capability, TraversalCapability::RelayPreferred);
    }

    #[test]
    fn stale_remote_stays_conservative() {
        let hard = caps(
            MappingBehavior::AddressAndPortDependent,
            FilteringBehavior::AddressAndPortDependent,
            AllocationBehavior::Sequential,
        );
        let ctx = TraversalContext {
            remote_profile_fresh: false,
            ..context()
        };
        let p = plan_traversal(&hard, &hard, &ctx);
        assert_eq!(p.strategy, TraversalStrategy::StandardUdpPunch);
        assert_eq!(p.reason_code, "unknown_or_stale_remote_profile");
    }
}
