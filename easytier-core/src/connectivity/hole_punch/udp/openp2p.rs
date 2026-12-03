//! OpenP2P magnitude/offset helpers.
//!
//! Ported from OpenP2P's `core/protocol.go` (`SymmetricHandshakeNum = 800`)
//! and `core/holepunch.go` (`r.Perm(65532)`, `randPorts[i] + 2`). Only the
//! numbers and the offset technique are borrowed; the surrounding scheduler
//! remains EasyTier's. These are the "量级旋钮" defaults that
//! [`super::tuning`] scales up for hard-symmetric NATs.

/// OpenP2P's symmetric-NAT handshake count. The baseline scan magnitude.
pub const SYMMETRIC_HANDSHAKE_NUM: u32 = 800;

/// OpenP2P randomises over the whole UDP port space.
pub const PERM_PORT_SPACE: u16 = 65532;

/// OpenP2P offsets each randomly chosen port by `+2` so a candidate also covers
/// the two adjacent allocations a shared allocator may hand out first.
pub const RAND_PORT_OFFSET: u16 = 2;

/// Apply the OpenP2P `+2` offset to a port, wrapping within `1..=65535`.
pub fn apply_port_offset(port: u16) -> u16 {
    apply_port_offset_by(port, RAND_PORT_OFFSET)
}

/// Apply an arbitrary forward offset to a port, wrapping within `1..=65535`
/// (port 0 is never a valid UDP port).
pub fn apply_port_offset_by(port: u16, offset: u16) -> u16 {
    if port == 0 {
        return 0;
    }
    let zero_based = u32::from(port - 1);
    let wrapped = (zero_based + u32::from(offset)) % u32::from(u16::MAX);
    (wrapped + 1) as u16
}

/// Map a shuffled pool to its OpenP2P `+2`-offset variant (order preserved).
pub fn offset_ports(ports: &[u16]) -> Vec<u16> {
    ports.iter().copied().map(apply_port_offset).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnitudes_match_openp2p() {
        assert_eq!(SYMMETRIC_HANDSHAKE_NUM, 800);
        assert_eq!(PERM_PORT_SPACE, 65532);
        assert_eq!(RAND_PORT_OFFSET, 2);
    }

    #[test]
    fn offset_adds_two_and_skips_zero() {
        assert_eq!(apply_port_offset(10), 12);
        assert_eq!(apply_port_offset(0), 0);
        // wrap: 65535 -> 1 -> +2 -> 2 (within 1..=65535)
        assert_eq!(apply_port_offset(65535), 2);
        assert_eq!(apply_port_offset(65534), 1);
    }

    #[test]
    fn offset_never_returns_zero_and_is_bijective() {
        let mut seen = std::collections::HashSet::new();
        for port in 1..=2000u16 {
            let shifted = apply_port_offset(port);
            assert!(shifted >= 1);
            assert!(seen.insert(shifted));
        }
    }

    #[test]
    fn offset_ports_preserves_order() {
        assert_eq!(offset_ports(&[1, 2, 3]), vec![3, 4, 5]);
    }
}
