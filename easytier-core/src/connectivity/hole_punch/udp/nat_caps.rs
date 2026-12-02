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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

/// The three RFC 4787 axes for one endpoint's UDP path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NatCapabilities {
    pub mapping: MappingBehavior,
    pub filtering: FilteringBehavior,
    pub allocation: AllocationBehavior,
}

impl Default for NatCapabilities {
    fn default() -> Self {
        Self {
            mapping: MappingBehavior::Unknown,
            filtering: FilteringBehavior::Unknown,
            allocation: AllocationBehavior::Unknown,
        }
    }
}

impl NatCapabilities {
    /// Derive the axes from the existing `NatType`. This is the compatibility
    /// path: it never adds probes, and `Unknown` maps to all-unknown.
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
            },
            NatType::NoPat => Self {
                mapping: M::EndpointIndependent,
                filtering: F::EndpointIndependent,
                allocation: A::PortPreserving,
            },
            NatType::FullCone => Self {
                mapping: M::EndpointIndependent,
                filtering: F::EndpointIndependent,
                allocation: A::Unknown,
            },
            NatType::Restricted => Self {
                mapping: M::EndpointIndependent,
                filtering: F::AddressDependent,
                allocation: A::Unknown,
            },
            NatType::PortRestricted => Self {
                mapping: M::EndpointIndependent,
                filtering: F::AddressAndPortDependent,
                allocation: A::Unknown,
            },
            NatType::Symmetric | NatType::SymUdpFirewall => Self {
                mapping: M::AddressAndPortDependent,
                filtering: F::AddressAndPortDependent,
                allocation: A::Random,
            },
            NatType::SymmetricEasyInc => Self {
                mapping: M::AddressAndPortDependent,
                filtering: F::AddressAndPortDependent,
                allocation: A::Sequential,
            },
            NatType::SymmetricEasyDec => Self {
                mapping: M::AddressAndPortDependent,
                filtering: F::AddressAndPortDependent,
                allocation: A::SequentialReverse,
            },
        }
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
            "mapping={:?} filtering={:?} allocation={:?}",
            self.mapping, self.filtering, self.allocation
        )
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
}
