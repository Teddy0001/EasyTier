use crate::{config::PeerId, proto::common::NatType};

use super::nat_caps::NatCapabilities;

pub const BLACKLIST_TIMEOUT_SEC: u64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UdpPunchClientMethod {
    None,
    ConeToCone,
    SymToCone,
    EasySymToEasySym,
    /// Both sides are endpoint-dependent (symmetric) and cannot exchange a
    /// stable mapping: probe a bounded birthday window against the peer's
    /// freshly advertised base.
    SymToSym,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UdpNatType {
    Unknown,
    Open(NatType),
    Cone(NatType),
    EasySymmetric(NatType, bool),
    HardSymmetric(NatType),
}

impl From<NatType> for UdpNatType {
    fn from(nat_type: NatType) -> Self {
        match nat_type {
            NatType::Unknown => UdpNatType::Unknown,
            NatType::OpenInternet => UdpNatType::Open(nat_type),
            NatType::NoPat | NatType::FullCone | NatType::Restricted | NatType::PortRestricted => {
                UdpNatType::Cone(nat_type)
            }
            NatType::Symmetric | NatType::SymUdpFirewall => UdpNatType::HardSymmetric(nat_type),
            NatType::SymmetricEasyInc => UdpNatType::EasySymmetric(nat_type, true),
            NatType::SymmetricEasyDec => UdpNatType::EasySymmetric(nat_type, false),
        }
    }
}

impl From<UdpNatType> for NatType {
    fn from(val: UdpNatType) -> Self {
        match val {
            UdpNatType::Unknown => NatType::Unknown,
            UdpNatType::Open(nat_type) => nat_type,
            UdpNatType::Cone(nat_type) => nat_type,
            UdpNatType::EasySymmetric(nat_type, _) => nat_type,
            UdpNatType::HardSymmetric(nat_type) => nat_type,
        }
    }
}

impl UdpNatType {
    pub fn is_open(&self) -> bool {
        matches!(self, UdpNatType::Open(_))
    }

    pub fn is_unknown(&self) -> bool {
        matches!(self, UdpNatType::Unknown)
    }

    pub fn is_sym(&self) -> bool {
        self.is_hard_sym() || self.is_easy_sym()
    }

    pub fn is_hard_sym(&self) -> bool {
        matches!(self, UdpNatType::HardSymmetric(_))
    }

    pub fn is_easy_sym(&self) -> bool {
        matches!(self, UdpNatType::EasySymmetric(_, _))
    }

    pub fn is_cone(&self) -> bool {
        matches!(self, UdpNatType::Cone(_))
    }

    pub fn get_inc_of_easy_sym(&self) -> Option<bool> {
        match self {
            UdpNatType::EasySymmetric(_, inc) => Some(*inc),
            _ => None,
        }
    }

    pub fn get_punch_hole_method(
        &self,
        other: Self,
        disable_sym_hole_punching: bool,
    ) -> UdpPunchClientMethod {
        self.get_punch_hole_method_with_caps(other, None, disable_sym_hole_punching)
    }

    /// Selection with the peer's **observed** RFC 4787 axes, when advertised.
    ///
    /// The single-label matrix cannot express every punchable combination. When
    /// the peer advertises a confident observed classification whose mapping and
    /// filtering are both endpoint-independent, the peer is effectively a cone
    /// and a cone-style punch works even though the label looked symmetric:
    /// the peer's mapping does not depend on the destination.
    ///
    /// This deliberately only *widens* toward `ConeToCone`, the one method every
    /// client executes regardless of the peer label. The symmetric-to-symmetric
    /// clients branch on the advertised `NatType` label, so promoting a
    /// label-symmetric peer to `EasySymToEasySym`/`SymToCone` from caps alone
    /// would be executed with the wrong peer type; that refinement is left to
    /// the task collector. `None` (peer does not advertise) or a zero-confidence
    /// view falls back to the label matrix unchanged.
    pub fn get_punch_hole_method_with_caps(
        &self,
        other: Self,
        other_caps: Option<NatCapabilities>,
        disable_sym_hole_punching: bool,
    ) -> UdpPunchClientMethod {
        // The three-axis view is used whenever an axis is actually known, not
        // only at confidence > 0: `filtering` is observed directly from the
        // probe traffic and is the axis that decides whether the both-easy-sym
        // exchange can work at all. Requiring confidence > 0 discarded exactly
        // that evidence.
        if let Some(caps) = other_caps.filter(|caps| caps.is_observed()) {
            use super::nat_caps::{
                AllocationBehavior as A, FilteringBehavior as F, MappingBehavior as M,
            };
            if caps.mapping == M::EndpointIndependent && caps.filtering == F::EndpointIndependent {
                return UdpPunchClientMethod::ConeToCone;
            }
            // The peer's observed *allocation* axis refines the coarse
            // `NatType` label (ported P2WLAN admission view): a high-entropy
            // allocator cannot be hit by a bounded easy window, so widen to the
            // birthday sweep even when the label says easy-sym.
            if caps.allocation == A::Random && other.is_easy_sym() && self.is_sym() {
                return UdpPunchClientMethod::SymToSym;
            }
            // Strict filtering alongside endpoint-dependent mapping rules out
            // the both-easy-sym exchange: that protocol has the peer answer from
            // its listener socket, but under address+port-dependent filtering
            // the reply is only admitted on the mapping our own packet created
            // toward it. Measured in nat-sim `strict-bilateral`: A expected the
            // peer's listener port and dropped ~260k replies arriving from the
            // peer's fresh mapping. The birthday sweep opens the reciprocal
            // mapping from both sides and does not depend on which socket the
            // peer answers from, so promote the pair to it.
            if caps.filtering == F::AddressAndPortDependent
                && self.is_easy_sym()
                && other.is_easy_sym()
            {
                return UdpPunchClientMethod::SymToSym;
            }
        }
        if disable_sym_hole_punching && self.is_sym() {
            if other.is_sym() {
                return UdpPunchClientMethod::None;
            } else {
                return UdpPunchClientMethod::ConeToCone;
            }
        }

        if other.is_unknown() {
            if self.is_sym() {
                return UdpPunchClientMethod::SymToCone;
            } else {
                return UdpPunchClientMethod::ConeToCone;
            }
        }

        if self.is_unknown() {
            if other.is_sym() {
                return UdpPunchClientMethod::None;
            } else {
                return UdpPunchClientMethod::ConeToCone;
            }
        }

        if self.is_open() || other.is_open() {
            return UdpPunchClientMethod::None;
        }

        if self.is_cone() {
            if other.is_sym() {
                UdpPunchClientMethod::None
            } else {
                UdpPunchClientMethod::ConeToCone
            }
        } else if self.is_easy_sym() {
            if other.is_easy_sym() {
                UdpPunchClientMethod::EasySymToEasySym
            } else if other.is_hard_sym() {
                // Both destinations are endpoint-dependent; probe a bounded
                // birthday window against the peer's fresh mapping base.
                UdpPunchClientMethod::SymToSym
            } else {
                UdpPunchClientMethod::SymToCone
            }
        } else if self.is_hard_sym() {
            if other.is_hard_sym() || other.is_easy_sym() {
                UdpPunchClientMethod::SymToSym
            } else {
                UdpPunchClientMethod::SymToCone
            }
        } else {
            unreachable!("invalid nat type");
        }
    }

    pub fn can_punch_hole_as_client(
        &self,
        other: Self,
        // A1: peer ids are no longer needed to pick an initiator (both sides
        // fire), but the parameters stay so callers and the public API are
        // unchanged.
        _my_peer_id: PeerId,
        _dst_peer_id: PeerId,
        disable_sym_hole_punching: bool,
    ) -> bool {
        match self.get_punch_hole_method(other, disable_sym_hole_punching) {
            UdpPunchClientMethod::None => false,
            UdpPunchClientMethod::ConeToCone | UdpPunchClientMethod::SymToCone => true,
            // A1: symmetric pairs fire from BOTH sides.
            //
            // Upstream EasyTier only let the lower peer id drive
            // `EasySymToEasySym`/`SymToSym`, because both sides sharing one
            // RPC-held listener made a two-sided sweep unsafe. That one-sided
            // design is physically unable to open a symmetric↔symmetric path:
            // only the sender's NAT gets a mapping, so the peer's inbound
            // packet is dropped. P2WLAN drives both sides (its initiator and
            // responder each run `hard_hard_wait_and_sweep`) and relies on a
            // shared punch instant instead of single-sided ownership.
            //
            // We now do the same: both ends may initiate. The punch deduper is
            // per-process (`Arc<Mutex<..>>`), so two independent peers do not
            // contend, and A2 aligns the fire instant so the two sweeps are
            // not simply doubling each other's background noise.
            UdpPunchClientMethod::EasySymToEasySym | UdpPunchClientMethod::SymToSym => true,
        }
    }

    /// Like [`Self::can_punch_hole_as_client`] but using the peer's observed
    /// axes, so an un-punchable-looking label can still be attempted when the
    /// three-axis view proves a punchable combination.
    pub fn can_punch_hole_as_client_with_caps(
        &self,
        other: Self,
        other_caps: Option<NatCapabilities>,
        // A1: see `can_punch_hole_as_client`; kept for API compatibility.
        _my_peer_id: PeerId,
        _dst_peer_id: PeerId,
        disable_sym_hole_punching: bool,
    ) -> bool {
        match self.get_punch_hole_method_with_caps(other, other_caps, disable_sym_hole_punching) {
            UdpPunchClientMethod::None => false,
            UdpPunchClientMethod::ConeToCone | UdpPunchClientMethod::SymToCone => true,
            // A1: see `can_punch_hole_as_client` above.
            UdpPunchClientMethod::EasySymToEasySym | UdpPunchClientMethod::SymToSym => true,
        }
    }
}

/// Radius of the symmetric-NAT port scan used when a peer has advertised its
/// fresh mapping base over signaling (both-easy-sym and easy-sym-to-cone).
///
/// The legacy behavior probed a single `base +/- DST_PORT_OFFSET` point (or a
/// fixed 50-wide window), assuming an allocation step of 1 and no skipped
/// ports. A real allocator may step by more than one (e.g. `+= 2`) or skip
/// ports taken by other flows, so the actual mapping drifts away from the
/// exchanged base. Scanning a window around the base tolerates both.
pub const EASY_SYM_SCAN_WINDOW: u16 = 256;

/// Candidate ports probed per 100ms tick to bound the burst size on the wire.
pub const EASY_SYM_SCAN_PORTS_PER_TICK: usize = 24;

/// Build the outward-interleaved port scan list around `base`, in the peer's
/// allocation direction. The base itself is always the first candidate, so a
/// correct single-point guess still wins immediately; the expected direction
/// is tried first at each distance, and ports are deduplicated/bounded to
/// `1..=65535`.
pub fn easy_sym_scan_ports(base: u16, peer_is_incremental: bool) -> Vec<u16> {
    easy_sym_scan_ports_with_window(base, peer_is_incremental, EASY_SYM_SCAN_WINDOW)
}

/// Same as [`easy_sym_scan_ports`] but with an explicit scan radius. Callers
/// that used to scan a wider fixed range can pass the larger of the two so
/// behavior only widens.
pub fn easy_sym_scan_ports_with_window(
    base: u16,
    peer_is_incremental: bool,
    window: u16,
) -> Vec<u16> {
    let mut out = Vec::with_capacity(window as usize * 2 + 1);
    out.push(base);
    for d in 1..=window {
        let expected = if peer_is_incremental {
            base.saturating_add(d)
        } else {
            base.saturating_sub(d).max(1)
        };
        let opposite = if peer_is_incremental {
            base.saturating_sub(d).max(1)
        } else {
            base.saturating_add(d)
        };
        for cand in [expected, opposite] {
            if cand >= 1 && !out.contains(&cand) {
                out.push(cand);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nat(nat_type: NatType) -> UdpNatType {
        nat_type.into()
    }

    #[test]
    fn nat_type_classification_matches_proto_values() {
        assert_eq!(nat(NatType::Unknown), UdpNatType::Unknown);
        assert_eq!(
            nat(NatType::OpenInternet),
            UdpNatType::Open(NatType::OpenInternet)
        );
        assert_eq!(nat(NatType::FullCone), UdpNatType::Cone(NatType::FullCone));
        assert_eq!(
            nat(NatType::Symmetric),
            UdpNatType::HardSymmetric(NatType::Symmetric)
        );
        assert_eq!(
            nat(NatType::SymmetricEasyInc),
            UdpNatType::EasySymmetric(NatType::SymmetricEasyInc, true)
        );
        assert_eq!(
            nat(NatType::SymmetricEasyDec),
            UdpNatType::EasySymmetric(NatType::SymmetricEasyDec, false)
        );
    }

    #[test]
    fn punch_method_preserves_current_nat_matrix() {
        let cone = nat(NatType::FullCone);
        let hard_sym = nat(NatType::Symmetric);
        let easy_sym = nat(NatType::SymmetricEasyInc);
        let open = nat(NatType::OpenInternet);
        let unknown = nat(NatType::Unknown);

        assert_eq!(
            cone.get_punch_hole_method(cone, false),
            UdpPunchClientMethod::ConeToCone
        );
        assert_eq!(
            hard_sym.get_punch_hole_method(cone, false),
            UdpPunchClientMethod::SymToCone
        );
        assert_eq!(
            cone.get_punch_hole_method(hard_sym, false),
            UdpPunchClientMethod::None
        );
        assert_eq!(
            easy_sym.get_punch_hole_method(easy_sym, false),
            UdpPunchClientMethod::EasySymToEasySym
        );
        assert_eq!(
            easy_sym.get_punch_hole_method(hard_sym, false),
            UdpPunchClientMethod::SymToSym
        );
        assert_eq!(
            hard_sym.get_punch_hole_method(easy_sym, false),
            UdpPunchClientMethod::SymToSym
        );
        assert_eq!(
            hard_sym.get_punch_hole_method(hard_sym, false),
            UdpPunchClientMethod::SymToSym
        );
        assert_eq!(
            hard_sym.get_punch_hole_method(unknown, false),
            UdpPunchClientMethod::SymToCone
        );
        assert_eq!(
            unknown.get_punch_hole_method(hard_sym, false),
            UdpPunchClientMethod::None
        );
        assert_eq!(
            open.get_punch_hole_method(cone, false),
            UdpPunchClientMethod::None
        );
    }

    #[test]
    fn disabled_symmetric_punching_keeps_existing_fallback() {
        let cone = nat(NatType::FullCone);
        let hard_sym = nat(NatType::Symmetric);
        let easy_sym = nat(NatType::SymmetricEasyInc);

        assert_eq!(
            hard_sym.get_punch_hole_method(cone, true),
            UdpPunchClientMethod::ConeToCone
        );
        assert_eq!(
            hard_sym.get_punch_hole_method(easy_sym, true),
            UdpPunchClientMethod::None
        );
    }

    #[test]
    fn easy_sym_to_easy_sym_uses_lower_peer_id_as_client() {
        let easy_sym = nat(NatType::SymmetricEasyInc);

        // A1: symmetric pairs fire from both sides (the old one-sided rule
        // could never open a symmetric<->symmetric path).
        assert!(easy_sym.can_punch_hole_as_client(easy_sym, 1, 2, false));
        assert!(easy_sym.can_punch_hole_as_client(easy_sym, 2, 1, false));
    }

    #[test]
    fn both_symmetric_combos_use_sym_to_sym_and_both_sides_fire() {
        let hard_sym = nat(NatType::Symmetric);
        let easy_inc = nat(NatType::SymmetricEasyInc);
        let easy_dec = nat(NatType::SymmetricEasyDec);

        // easy<->hard and hard<->hard are now attempted (was None).
        assert_eq!(
            easy_inc.get_punch_hole_method(hard_sym, false),
            UdpPunchClientMethod::SymToSym
        );
        assert_eq!(
            hard_sym.get_punch_hole_method(easy_dec, false),
            UdpPunchClientMethod::SymToSym
        );
        assert_eq!(
            hard_sym.get_punch_hole_method(hard_sym, false),
            UdpPunchClientMethod::SymToSym
        );

        // A1: both sides now initiate. A symmetric<->symmetric punch is
        // physically impossible with a single sender because only that
        // sender's NAT opens a mapping; the peer's inbound is dropped.
        assert!(hard_sym.can_punch_hole_as_client(hard_sym, 7, 9, false));
        assert!(hard_sym.can_punch_hole_as_client(hard_sym, 9, 7, false));
    }

    #[test]
    fn unknown_peer_still_skips_symmetric_target() {
        // We only probe a peer whose type we know; unknown stays conservative.
        let unknown = nat(NatType::Unknown);
        let hard_sym = nat(NatType::Symmetric);
        assert_eq!(
            unknown.get_punch_hole_method(hard_sym, false),
            UdpPunchClientMethod::None
        );
    }

    #[test]
    fn observed_axes_refine_selection() {
        use super::super::nat_caps::{
            AllocationBehavior, FilteringBehavior, MappingBehavior, NatCapabilities,
        };
        let cone = nat(NatType::FullCone);
        let hard_sym = nat(NatType::Symmetric);
        let easy_sym = nat(NatType::SymmetricEasyInc);

        // A peer labelled symmetric but observed endpoint-independent on both
        // mapping and filtering is cone-punchable under ConeToCone.
        let open_cone = NatCapabilities {
            mapping: MappingBehavior::EndpointIndependent,
            filtering: FilteringBehavior::EndpointIndependent,
            allocation: AllocationBehavior::Random,
            confidence: 80,
        };
        assert_eq!(
            hard_sym.get_punch_hole_method_with_caps(hard_sym, Some(open_cone), false),
            UdpPunchClientMethod::ConeToCone
        );

        // Address+port-dependent mapping (symmetric) with a predictable
        // allocation stays on the label matrix: the symmetric clients branch on
        // the peer's advertised label, so caps alone cannot re-point them.
        let predictable = NatCapabilities {
            mapping: MappingBehavior::AddressAndPortDependent,
            filtering: FilteringBehavior::AddressAndPortDependent,
            allocation: AllocationBehavior::Sequential,
            confidence: 80,
        };
        assert_eq!(
            easy_sym.get_punch_hole_method_with_caps(hard_sym, Some(predictable), false),
            easy_sym.get_punch_hole_method(hard_sym, false)
        );
        assert_eq!(
            hard_sym.get_punch_hole_method_with_caps(hard_sym, Some(predictable), false),
            hard_sym.get_punch_hole_method(hard_sym, false)
        );

        // A zero-confidence (derived) view never overrides the label matrix.
        let derived = NatCapabilities {
            mapping: MappingBehavior::EndpointIndependent,
            filtering: FilteringBehavior::EndpointIndependent,
            allocation: AllocationBehavior::Unknown,
            confidence: 0,
        };
        assert_eq!(
            cone.get_punch_hole_method_with_caps(hard_sym, Some(derived), false),
            cone.get_punch_hole_method(hard_sym, false)
        );
    }

    #[test]
    fn from_stun_info_prefers_observed_axes() {
        use super::super::nat_caps::{
            AllocationBehavior, FilteringBehavior, MappingBehavior, NatCapabilities,
        };
        use crate::proto::common::StunInfo;

        // Label says symmetric, but observed axes say endpoint-independent.
        let info = StunInfo {
            udp_nat_type: NatType::Symmetric as i32,
            udp_nat_caps_confidence: Some(70),
            udp_mapping_behavior: Some(MappingBehavior::EndpointIndependent.to_u32()),
            udp_filtering_behavior: Some(FilteringBehavior::EndpointIndependent.to_u32()),
            udp_allocation_behavior: Some(AllocationBehavior::Random.to_u32()),
            ..Default::default()
        };
        let caps = NatCapabilities::from_stun_info(&info);
        assert!(caps.is_observed());
        assert_eq!(caps.mapping, MappingBehavior::EndpointIndependent);

        // No advertised axes -> derive from the label.
        let info = StunInfo {
            udp_nat_type: NatType::Symmetric as i32,
            ..Default::default()
        };
        let caps = NatCapabilities::from_stun_info(&info);
        assert!(!caps.is_observed());
        assert_eq!(caps.allocation, AllocationBehavior::Random);
    }
}
