use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};

use quanta::Instant;

/// Default cap on concurrently held public UDP punch listeners.
pub const DEFAULT_MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS: usize = 4;

/// The widest listener cap any intensity may request (the aggressive budget).
pub const MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS: usize = 8;
/// Hard ceiling so a bad config cannot exhaust file descriptors.
const LISTENER_HARD_CEILING: usize = 64;

static MAX_LISTENERS: AtomicUsize = AtomicUsize::new(DEFAULT_MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS);

/// The current listener cap. A punch-intensity change can widen it so hard
/// symmetric trials hold more concurrent listener sockets.
pub fn max_public_listeners() -> usize {
    MAX_LISTENERS.load(Ordering::Relaxed)
}

/// Set the listener cap (clamped to a sane range so a bad config cannot exhaust
/// file descriptors).
pub fn set_max_public_listeners(value: usize) {
    MAX_LISTENERS.store(value.clamp(1, LISTENER_HARD_CEILING), Ordering::Relaxed);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReusableUdpPunchListener {
    pub running: bool,
    pub mapped_addr: SocketAddr,
    pub has_port_mapping_lease: bool,
    pub last_active_time: Instant,
}

pub fn can_reuse_public_listener(listener: &ReusableUdpPunchListener) -> bool {
    listener.running && !listener.mapped_addr.ip().is_unspecified()
}

pub fn can_reuse_port_mapping_listener(listener: &ReusableUdpPunchListener) -> bool {
    can_reuse_public_listener(listener) && listener.has_port_mapping_lease
}

pub fn select_reusable_public_listener_idx(
    listeners: &[ReusableUdpPunchListener],
) -> Option<usize> {
    listeners
        .iter()
        .enumerate()
        .filter(|(_, listener)| can_reuse_public_listener(listener))
        .max_by_key(|(_, listener)| listener.last_active_time)
        .map(|(idx, _)| idx)
}

pub fn select_reusable_port_mapping_listener_idx(
    listeners: &[ReusableUdpPunchListener],
) -> Option<usize> {
    listeners
        .iter()
        .enumerate()
        .filter(|(_, listener)| can_reuse_port_mapping_listener(listener))
        .max_by_key(|(_, listener)| listener.last_active_time)
        .map(|(idx, _)| idx)
}

pub fn should_create_public_listener(
    current_listener_count: usize,
    has_reusable_listener: bool,
    has_port_mapping_listener: bool,
    force_new_listener: bool,
    prefer_port_mapping: bool,
) -> bool {
    if current_listener_count >= max_public_listeners() {
        return false;
    }

    if current_listener_count == 0 {
        return true;
    }

    if force_new_listener {
        return true;
    }

    // A2/D9: prefer a UPnP port-mapped listener, but do NOT keep recreating
    // one forever when the environment cannot provide a lease (no UPnP / no
    // NAT-PMP, e.g. --no-tun in a VM or a carrier that blocks IGD).
    //
    // Previous behaviour: `prefer_port_mapping && !has_port_mapping_listener`
    // returned true unconditionally, so every punch round created a fresh
    // listener. Each new socket gets a new NAT mapping, so the mapping the
    // peer was told about is already stale when it punches - the punch then
    // fails, the retry creates yet another listener, and the two sides chase
    // each other indefinitely. That is exactly the loop observed in the
    // kernel lab (15 listener recreations in 150s, zero successful punches).
    //
    // We now only spend one extra listener looking for a mapping: if a
    // reusable listener already exists we use it instead of recreating.
    if prefer_port_mapping && !has_port_mapping_listener && !has_reusable_listener {
        return true;
    }

    !has_reusable_listener
}

pub fn should_retry_public_listener_selection(
    force_new_listener: bool,
    current_listener_count: usize,
    prefer_port_mapping: bool,
    has_port_mapping_listener: bool,
) -> bool {
    if prefer_port_mapping && has_port_mapping_listener {
        return false;
    }

    !force_new_listener && current_listener_count < max_public_listeners()
}

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, SocketAddr, SocketAddrV4},
        time::Duration,
    };

    use super::*;

    fn listener(
        port: u16,
        running: bool,
        has_port_mapping_lease: bool,
        active_age: Duration,
    ) -> ReusableUdpPunchListener {
        ReusableUdpPunchListener {
            running,
            mapped_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)),
            has_port_mapping_lease,
            last_active_time: Instant::now() - active_age,
        }
    }

    #[test]
    fn listener_selection_prefers_reuse_before_cap() {
        assert!(!should_create_public_listener(1, true, true, false, false));
        assert!(!should_create_public_listener(
            MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS,
            true,
            true,
            false,
            false
        ));
    }

    #[test]
    fn listener_selection_creates_when_empty_or_no_reusable_listener() {
        assert!(should_create_public_listener(0, false, false, false, false));
        assert!(should_create_public_listener(1, false, false, false, false));
    }

    #[test]
    fn listener_selection_force_new_respects_cap() {
        assert!(should_create_public_listener(1, true, true, true, false));
        assert!(!should_create_public_listener(
            MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS,
            true,
            true,
            true,
            false
        ));
    }

    #[test]
    fn listener_selection_prefers_port_mapping_until_available() {
        // A2/D9: one extra listener is allowed while hunting for a UPnP
        // mapping, but once a reusable listener exists we must NOT keep
        // creating new ones just because no lease appeared. Recreating on
        // every round changes the NAT mapping, so the peer's advertised
        // mapping goes stale and the punch can never land.
        assert!(!should_create_public_listener(1, true, false, false, true));
        assert!(!should_create_public_listener(1, true, true, false, true));
        // With no reusable listener we still (re)create.
        assert!(should_create_public_listener(1, false, false, false, true));
        assert!(should_create_public_listener(0, false, false, false, true));
        // Explicit force always creates.
        assert!(should_create_public_listener(1, true, true, true, true));
    }

    #[test]
    fn listener_selection_retry_respects_cap() {
        assert!(should_retry_public_listener_selection(
            false, 1, false, false
        ));
        assert!(!should_retry_public_listener_selection(
            false,
            MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS,
            false,
            false
        ));
        assert!(!should_retry_public_listener_selection(
            true, 1, false, false
        ));
        assert!(!should_retry_public_listener_selection(
            false, 1, true, true
        ));
    }

    #[test]
    fn selects_most_recent_reusable_public_listener() {
        let listeners = vec![
            listener(1000, true, false, Duration::from_secs(10)),
            listener(1001, false, false, Duration::from_secs(1)),
            listener(1002, true, false, Duration::from_secs(2)),
        ];

        assert_eq!(select_reusable_public_listener_idx(&listeners), Some(2));
    }

    #[test]
    fn selects_most_recent_reusable_port_mapping_listener() {
        let listeners = vec![
            listener(1000, true, false, Duration::from_secs(1)),
            listener(1001, true, true, Duration::from_secs(10)),
            listener(1002, true, true, Duration::from_secs(2)),
        ];

        assert_eq!(
            select_reusable_port_mapping_listener_idx(&listeners),
            Some(2)
        );
    }

    #[test]
    fn unspecified_addr_is_not_reusable() {
        let mut listener = listener(1000, true, true, Duration::ZERO);
        listener.mapped_addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 1000));

        assert!(!can_reuse_public_listener(&listener));
        assert!(!can_reuse_port_mapping_listener(&listener));
    }
}
