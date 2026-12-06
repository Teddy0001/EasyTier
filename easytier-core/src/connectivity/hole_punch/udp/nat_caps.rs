//! RFC 4787 NAT behavior as three independent axes.
//!
//! EasyTier's `NatType` collapses NAT behavior into one label. For punch
//! strategy selection the useful information is the separate mapping /
//! filtering / allocation axes, because combinations that one label cannot
//! express (e.g. address-dependent mapping with endpoint-independent
//! filtering) are punchable. This module derives the three axes from the
//! existing `NatType` plus the observations EasyTier already gathers, without
//! changing the wire `NatType` or adding probes.

use crate::proto::common::NatType;

/// How a NAT assigns an external mapping (RFC 4787 §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MappingBehavior {
    /// Same external mapping regardless of destination (cone-like).
    EndpointIndependent,
    /// Mapping depends on the destination address.
    AddressDependent,
    /// Mapping depends on destination address and port (symmetric).
    AddressAndPortDependent,
    /// Not enough observations.
    Unknown,
}

/// Which inbound packets a NAT forwards (RFC 4787 §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilteringBehavior {
    /// Any external host may send.
    EndpointIndependent,
    /// Only hosts the internal endpoint has sent to.
    AddressDependent,
    /// Only the exact address+port the internal endpoint has sent to.
    AddressAndPortDependent,
    /// Not enough observations.
    Unknown,
}

/// How a NAT picks the external port for a new mapping (RFC 4787 §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AllocationBehavior {
    /// External port equals the internal port.
    PortPreserving,
    /// Ports advance monotonically (predictable).
    Sequential,
    /// Ports advance monotonically downward (predictable).
    SequentialReverse,
    /// Ports are effectively random (not predictable).
    Random,
    /// Not enough observations.
    Unknown,
}

impl MappingBehavior {
    /// Stable on-wire code (also used as the proto field value).
    pub fn to_u32(self) -> u32 {
        match self {
            MappingBehavior::EndpointIndependent => 1,
            MappingBehavior::AddressDependent => 2,
            MappingBehavior::AddressAndPortDependent => 3,
            MappingBehavior::Unknown => 0,
        }
    }

    pub fn from_u32(value: u32) -> Self {
        match value {
            1 => MappingBehavior::EndpointIndependent,
            2 => MappingBehavior::AddressDependent,
            3 => MappingBehavior::AddressAndPortDependent,
            _ => MappingBehavior::Unknown,
        }
    }
}

impl FilteringBehavior {
    pub fn to_u32(self) -> u32 {
        match self {
            FilteringBehavior::EndpointIndependent => 1,
            FilteringBehavior::AddressDependent => 2,
            FilteringBehavior::AddressAndPortDependent => 3,
            FilteringBehavior::Unknown => 0,
        }
    }

    pub fn from_u32(value: u32) -> Self {
        match value {
            1 => FilteringBehavior::EndpointIndependent,
            2 => FilteringBehavior::AddressDependent,
            3 => FilteringBehavior::AddressAndPortDependent,
            _ => FilteringBehavior::Unknown,
        }
    }
}

impl AllocationBehavior {
    pub fn to_u32(self) -> u32 {
        match self {
            AllocationBehavior::PortPreserving => 1,
            AllocationBehavior::Sequential => 2,
            AllocationBehavior::SequentialReverse => 3,
            AllocationBehavior::Random => 4,
            AllocationBehavior::Unknown => 0,
        }
    }

    pub fn from_u32(value: u32) -> Self {
        match value {
            1 => AllocationBehavior::PortPreserving,
            2 => AllocationBehavior::Sequential,
            3 => AllocationBehavior::SequentialReverse,
            4 => AllocationBehavior::Random,
            _ => AllocationBehavior::Unknown,
        }
    }
}

/// The three RFC 4787 axes for one endpoint's UDP path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NatCapabilities {
    pub mapping: MappingBehavior,
    pub filtering: FilteringBehavior,
    pub allocation: AllocationBehavior,
    /// 0-100. `from_nat_type` derives without observation, so it reports 0; the
    /// observation path reports a non-zero value when samples backed the axes.
    /// Axis selection prefers a confident observed view over a derived label.
    pub confidence: u8,
}

impl Default for NatCapabilities {
    fn default() -> Self {
        Self {
            mapping: MappingBehavior::Unknown,
            filtering: FilteringBehavior::Unknown,
            allocation: AllocationBehavior::Unknown,
            confidence: 0,
        }
    }
}

/// Observations collected by the STUN detector for one UDP path, in the form the
/// three-axis classifier needs. Ported from P2WLAN's `detection.rs` +
/// `mapping.rs`: mapping from cross-destination port stability, filtering from
/// the RFC 3489 change-request responses, allocation from the port model.
#[derive(Debug, Clone)]
pub struct NatObservations {
    /// Public mapped ports observed in send order (one per STUN response).
    pub mapped_ports: Vec<u16>,
    /// Whether a response arrived from a changed IP+port (change-request).
    pub has_ip_changed_resp: bool,
    /// Whether a response arrived from a changed port only.
    pub has_port_changed_resp: bool,
    /// Whether the local address equals the mapped address (no NAT).
    pub is_open_internet: bool,
    /// Whether the mapped port equals the local port (no PAT).
    pub is_no_pat: bool,
    /// Whether at least two distinct STUN servers answered.
    pub multi_server: bool,
    /// Whether at least one CHANGE-REQUEST probe was sent at all.
    ///
    /// Needed to tell "the server answered no change-request" (strict
    /// filtering) apart from "we never asked" (a plain Binding probe only).
    /// Without it the two cases are indistinguishable and strict filtering
    /// silently degrades to the derived label.
    pub sent_change_request: bool,
}

impl NatObservations {
    fn has_enough_for_allocation(&self) -> bool {
        self.mapped_ports.len() >= 3
    }
}

impl NatCapabilities {
    /// Derive the axes from the existing `NatType`. This is the compatibility
    /// path: it never adds probes, and `Unknown` maps to all-unknown. The
    /// reported `confidence` is 0 because nothing was observed directly.
    pub fn from_nat_type(nat: NatType) -> Self {
        use AllocationBehavior as A;
        use FilteringBehavior as F;
        use MappingBehavior as M;
        match nat {
            NatType::Unknown => Self::default(),
            NatType::OpenInternet => Self {
                mapping: M::EndpointIndependent,
                filtering: F::EndpointIndependent,
                allocation: A::Unknown,
                confidence: 0,
            },
            NatType::NoPat => Self {
                mapping: M::EndpointIndependent,
                filtering: F::EndpointIndependent,
                allocation: A::PortPreserving,
                confidence: 0,
            },
            NatType::FullCone => Self {
                mapping: M::EndpointIndependent,
                filtering: F::EndpointIndependent,
                allocation: A::Unknown,
                confidence: 0,
            },
            NatType::Restricted => Self {
                mapping: M::EndpointIndependent,
                filtering: F::AddressDependent,
                allocation: A::Unknown,
                confidence: 0,
            },
            NatType::PortRestricted => Self {
                mapping: M::EndpointIndependent,
                filtering: F::AddressAndPortDependent,
                allocation: A::Unknown,
                confidence: 0,
            },
            NatType::Symmetric | NatType::SymUdpFirewall => Self {
                mapping: M::AddressAndPortDependent,
                filtering: F::AddressAndPortDependent,
                allocation: A::Random,
                confidence: 0,
            },
            NatType::SymmetricEasyInc => Self {
                mapping: M::AddressAndPortDependent,
                filtering: F::AddressAndPortDependent,
                allocation: A::Sequential,
                confidence: 0,
            },
            NatType::SymmetricEasyDec => Self {
                mapping: M::AddressAndPortDependent,
                filtering: F::AddressAndPortDependent,
                allocation: A::SequentialReverse,
                confidence: 0,
            },
        }
    }

    /// Classify the three axes from STUN observations plus the derived label.
    ///
    /// This is the observed path (item A): it is behavior-neutral for strategy
    /// selection (which still consumes [`Self::from_nat_type`]), but it lets the
    /// controller prefer an observed, confident view when one is available.
    ///
    /// - **mapping**: cross-destination port stability (RFC 4787 §4.1). All
    ///   observed mapped ports equal ⇒ endpoint-independent; two or more
    ///   distinct ports across destinations ⇒ address+port dependent.
    /// - **filtering**: the CHANGE-REQUEST responses (RFC 4787 §5); when the
    ///   server did not answer them, fall back to the derived label.
    /// - **allocation**: the port model over the send-ordered mapped ports.
    pub fn from_observations(observations: &NatObservations, derived: NatType) -> Self {
        use AllocationBehavior as A;
        use FilteringBehavior as F;
        use MappingBehavior as M;

        if observations.is_open_internet {
            return Self {
                mapping: M::EndpointIndependent,
                filtering: F::EndpointIndependent,
                allocation: if observations.is_no_pat {
                    A::PortPreserving
                } else {
                    A::Unknown
                },
                confidence: 90,
            };
        }

        // Mapping: endpoint-independent iff every destination saw one port.
        let distinct_ports: std::collections::BTreeSet<u16> =
            observations.mapped_ports.iter().copied().collect();
        let mapping = match distinct_ports.len() {
            0 => M::Unknown,
            1 => M::EndpointIndependent,
            _ => M::AddressAndPortDependent,
        };

        // Filtering: only the change-request probes can separate the cone
        // sub-types; without them, trust the derived label.
        let derived_caps = Self::from_nat_type(derived);
        let filtering = if observations.has_ip_changed_resp {
            F::EndpointIndependent
        } else if observations.has_port_changed_resp {
            F::AddressDependent
        } else if observations.sent_change_request {
            // CHANGE-REQUEST probes went out and *none* came back from a
            // changed endpoint. That is exactly RFC 4787 address+port-dependent
            // filtering: the NAT only admits the peer we already sent to, so an
            // alternate observer cannot answer. Trusting the derived label here
            // would report PortRestricted for a genuinely strict NAT and hide
            // the fact that the both-easy-sym exchange cannot work.
            F::AddressAndPortDependent
        } else {
            match derived_caps.filtering {
                F::Unknown if mapping == M::EndpointIndependent => F::AddressAndPortDependent,
                other => other,
            }
        };

        // Allocation: from the admission view over the send-ordered mapped
        // ports. The admission view (`infer_allocation_model` +
        // `allocation_from_admission`) uses the confidence and distribution
        // statistics, so a stable/small-window allocator is not mistaken for a
        // random one. This axis is what gets advertised and feeds
        // `get_punch_hole_method_with_caps` on the peer side.
        let allocation = if mapping == M::EndpointIndependent {
            if observations.is_no_pat {
                A::PortPreserving
            } else {
                A::Unknown
            }
        } else if observations.has_enough_for_allocation() {
            let mapping_observations: Vec<super::port_model::MappingObservation> = observations
                .mapped_ports
                .iter()
                .enumerate()
                .map(|(idx, port)| super::port_model::MappingObservation {
                    sequence: idx as u16,
                    observed_port: *port,
                    observed_ip: std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
                    sent_at_ms: idx as u64,
                    responded_at_ms: idx as u64 + 1,
                })
                .collect();
            let admission = super::port_model::infer_allocation_model(&mapping_observations);
            allocation_from_admission(&admission)
        } else {
            // Without enough samples, keep the derived allocation as a hint.
            derived_caps.allocation
        };

        let confidence = match (mapping, filtering, allocation) {
            (M::Unknown, _, _) => 0,
            (_, _, A::Unknown) => 50,
            _ if observations.multi_server && observations.mapped_ports.len() >= 3 => 80,
            _ => 60,
        };

        Self {
            mapping,
            filtering,
            allocation,
            confidence,
        }
    }

    /// Prefer an observed, confident classification over a derived label. The
    /// caller passes the derivation from the on-the-wire `NatType`.
    pub fn preferred_observed(&self) -> Option<&Self> {
        (self.confidence > 0).then_some(self)
    }

    /// Whether this classification carries observed evidence (not just a
    /// derived label). Only an observed view may override the label matrix.
    pub fn is_observed(&self) -> bool {
        self.confidence > 0
    }

    /// Whether any of the three axes carries real information.
    ///
    /// `is_observed` requires confidence > 0, which is only set once the full
    /// classification converged. Individual axes are learned earlier and are
    /// independently useful: `filtering` in particular decides whether the
    /// both-easy-sym exchange can work at all.
    pub fn has_any_axis_observed(&self) -> bool {
        self.confidence > 0
            || self.mapping != super::nat_caps::MappingBehavior::Unknown
            || self.filtering != super::nat_caps::FilteringBehavior::Unknown
            || self.allocation != super::nat_caps::AllocationBehavior::Unknown
    }

    /// Reconstruct from the advertised `StunInfo` axes. When the peer supplied
    /// an observed classification (confidence > 0) it is returned; otherwise
    /// the single `udp_nat_type` label is derived.
    pub fn from_stun_info(info: &crate::proto::common::StunInfo) -> Self {
        let derived = NatType::try_from(info.udp_nat_type).unwrap_or(NatType::Unknown);
        let confidence = info.udp_nat_caps_confidence.unwrap_or(0).min(100) as u8;
        let observed = NatCapabilities {
            mapping: MappingBehavior::from_u32(info.udp_mapping_behavior.unwrap_or(0)),
            filtering: FilteringBehavior::from_u32(info.udp_filtering_behavior.unwrap_or(0)),
            allocation: AllocationBehavior::from_u32(info.udp_allocation_behavior.unwrap_or(0)),
            confidence,
        };
        if confidence > 0 {
            return observed;
        }
        // Confidence only expresses how *complete* the classification is. The
        // individual axes are already measured (the CHANGE-REQUEST probes run
        // regardless), and `filtering` in particular is the one that decides
        // whether strict filtering forbids the both-easy-sym exchange. Dropping
        // a known axis merely because the combined score is still 0 loses real
        // evidence and makes strict filtering indistinguishable from an
        // ordinary symmetric NAT.
        if observed.filtering != FilteringBehavior::Unknown {
            return observed;
        }
        Self::from_nat_type(derived)
    }

    /// True when the external mapping does not depend on the destination.
    pub fn mapping_is_endpoint_independent(&self) -> bool {
        self.mapping == MappingBehavior::EndpointIndependent
    }

    /// True when the destination-dependent mapping ports are predictable.
    pub fn allocation_is_predictable(&self) -> bool {
        matches!(
            self.allocation,
            AllocationBehavior::Sequential
                | AllocationBehavior::SequentialReverse
                | AllocationBehavior::PortPreserving
        )
    }

    /// True when a bounded birthday sweep is the only option (random ports).
    pub fn needs_birthday_sweep(&self) -> bool {
        self.mapping == MappingBehavior::AddressAndPortDependent
            && self.allocation == AllocationBehavior::Random
    }

    /// A short label for logs / diagnostics.
    pub fn label(&self) -> String {
        format!(
            "mapping={:?} filtering={:?} allocation={:?} confidence={}",
            self.mapping, self.filtering, self.allocation, self.confidence
        )
    }
}

/// Map a port-model kind to the RFC 4787 allocation axis.
///
/// Superseded by [`allocation_from_admission`] over the admission view; kept as
/// a faithful P2WLAN port for callers that only have a raw model kind.
///
/// Non-algorithm: superseded helper (no production caller in P2WLAN either).
#[allow(dead_code)]
fn allocation_from_model(kind: &super::port_model::PortModelKind) -> AllocationBehavior {
    use super::port_model::PortModelKind as K;
    match kind {
        K::Stable => AllocationBehavior::PortPreserving,
        K::FixedStep { step } | K::Linear { step } | K::NoisyLinear { step } => {
            if *step >= 0 {
                AllocationBehavior::Sequential
            } else {
                AllocationBehavior::SequentialReverse
            }
        }
        K::Periodic { .. } => AllocationBehavior::Sequential,
        K::MonotonicWindow { direction } => {
            if *direction >= 0 {
                AllocationBehavior::Sequential
            } else {
                AllocationBehavior::SequentialReverse
            }
        }
        K::Unpredictable { .. } => AllocationBehavior::Random,
    }
}

/// Map an [`super::port_model::AllocationModelKind`] (the admission view) to the
/// RFC 4787 allocation axis. Unlike the raw model kind, this uses the
/// confidence and distribution statistics, so a stable/small-window allocator
/// is not mistaken for a random one.
pub fn allocation_from_admission(model: &super::port_model::AllocationModel) -> AllocationBehavior {
    use super::port_model::AllocationModelKind as K;
    match model.kind {
        K::Stable => AllocationBehavior::PortPreserving,
        K::FixedStep { step } => {
            if step >= 0 {
                AllocationBehavior::Sequential
            } else {
                AllocationBehavior::SequentialReverse
            }
        }
        K::SmallWindow { direction, .. } => {
            if direction >= 0 {
                AllocationBehavior::Sequential
            } else {
                AllocationBehavior::SequentialReverse
            }
        }
        K::HighEntropy => AllocationBehavior::Random,
        K::Unknown => AllocationBehavior::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_is_all_unknown() {
        let c = NatCapabilities::from_nat_type(NatType::Unknown);
        assert_eq!(c, NatCapabilities::default());
        assert!(!c.mapping_is_endpoint_independent());
        assert!(!c.allocation_is_predictable());
        assert!(!c.needs_birthday_sweep());
    }

    #[test]
    fn cone_family_is_endpoint_independent_mapping() {
        for nat in [NatType::OpenInternet, NatType::NoPat, NatType::FullCone] {
            let c = NatCapabilities::from_nat_type(nat);
            assert_eq!(c.mapping, MappingBehavior::EndpointIndependent);
            assert_eq!(c.filtering, FilteringBehavior::EndpointIndependent);
        }
        // NoPat preserves the port.
        assert_eq!(
            NatCapabilities::from_nat_type(NatType::NoPat).allocation,
            AllocationBehavior::PortPreserving
        );
    }

    #[test]
    fn restricted_families_only_change_filtering() {
        let r = NatCapabilities::from_nat_type(NatType::Restricted);
        assert_eq!(r.mapping, MappingBehavior::EndpointIndependent);
        assert_eq!(r.filtering, FilteringBehavior::AddressDependent);

        let pr = NatCapabilities::from_nat_type(NatType::PortRestricted);
        assert_eq!(pr.mapping, MappingBehavior::EndpointIndependent);
        assert_eq!(pr.filtering, FilteringBehavior::AddressAndPortDependent);
    }

    #[test]
    fn symmetric_families_differ_only_in_allocation() {
        let inc = NatCapabilities::from_nat_type(NatType::SymmetricEasyInc);
        let dec = NatCapabilities::from_nat_type(NatType::SymmetricEasyDec);
        let hard = NatCapabilities::from_nat_type(NatType::Symmetric);

        for c in [inc, dec, hard] {
            assert_eq!(c.mapping, MappingBehavior::AddressAndPortDependent);
        }
        assert_eq!(inc.allocation, AllocationBehavior::Sequential);
        assert_eq!(dec.allocation, AllocationBehavior::SequentialReverse);
        assert_eq!(hard.allocation, AllocationBehavior::Random);

        // Predictable vs birthday distinguishing behavior.
        assert!(inc.allocation_is_predictable());
        assert!(dec.allocation_is_predictable());
        assert!(!inc.needs_birthday_sweep());
        assert!(hard.needs_birthday_sweep());
    }

    fn observations(ports: &[u16]) -> NatObservations {
        NatObservations {
            mapped_ports: ports.to_vec(),
            has_ip_changed_resp: false,
            has_port_changed_resp: false,
            is_open_internet: false,
            is_no_pat: false,
            multi_server: ports.len() >= 2,
            sent_change_request: false,
        }
    }

    #[test]
    fn observed_port_change_means_address_and_port_dependent_mapping() {
        let caps = NatCapabilities::from_observations(
            &observations(&[40000, 40001, 40002]),
            NatType::Symmetric,
        );
        assert_eq!(caps.mapping, MappingBehavior::AddressAndPortDependent);
        assert_eq!(caps.allocation, AllocationBehavior::Sequential);
        assert!(caps.confidence > 0);
    }

    #[test]
    fn observed_stable_ports_means_endpoint_independent_mapping() {
        let caps = NatCapabilities::from_observations(
            &observations(&[40000, 40000, 40000]),
            NatType::PortRestricted,
        );
        assert_eq!(caps.mapping, MappingBehavior::EndpointIndependent);
        assert_eq!(caps.filtering, FilteringBehavior::AddressAndPortDependent);
    }

    #[test]
    fn observed_open_internet_is_endpoint_independent() {
        let mut obs = observations(&[40000]);
        obs.is_open_internet = true;
        obs.is_no_pat = true;
        let caps = NatCapabilities::from_observations(&obs, NatType::OpenInternet);
        assert_eq!(caps.mapping, MappingBehavior::EndpointIndependent);
        assert_eq!(caps.filtering, FilteringBehavior::EndpointIndependent);
        assert_eq!(caps.allocation, AllocationBehavior::PortPreserving);
        assert!(caps.preferred_observed().is_some());
    }

    #[test]
    fn observed_random_ports_need_birthday_sweep() {
        // Mixed direction => unpredictable allocator => random.
        let caps = NatCapabilities::from_observations(
            &observations(&[40000, 40002, 40001, 40004]),
            NatType::Symmetric,
        );
        assert_eq!(caps.allocation, AllocationBehavior::Random);
        assert!(caps.needs_birthday_sweep());
    }

    #[test]
    fn derived_label_has_zero_confidence() {
        assert_eq!(
            NatCapabilities::from_nat_type(NatType::Symmetric).confidence,
            0
        );
        assert!(
            NatCapabilities::from_nat_type(NatType::Symmetric)
                .preferred_observed()
                .is_none()
        );
    }
}
