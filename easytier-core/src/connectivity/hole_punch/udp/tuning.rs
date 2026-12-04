//! Runtime-tunable hole-punch aggressiveness.
//!
//! All symmetric-NAT scan sizes live here so the "how hard do we probe" knob is
//! one place. `Balanced` keeps the historical EasyTier values (no behavior
//! change by default); `Aggressive` borrows OpenP2P's larger scan magnitudes;
//! `Conservative` stays close to the legacy single-point behavior for
//! networks that rate-limit or flag port scanning.

/// How hard the symmetric-NAT paths probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PunchIntensity {
    /// Minimal probing: smallest socket arrays and scan windows.
    Conservative,
    /// Historical EasyTier defaults (no behavior change).
    #[default]
    Balanced,
    /// Large arrays / wide scans (OpenP2P-scale). Higher success on hard
    /// symmetric NATs, but more packets and more risk of being rate-limited.
    Aggressive,
}

/// Concrete scan parameters derived from a [`PunchIntensity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PunchTuning {
    /// UDP socket-array size for hard-symmetric birthday attacks.
    pub hard_sym_socket_count: usize,
    /// UDP socket-array size when both peers are easy-symmetric.
    pub both_easy_sym_socket_count: usize,
    /// Radius of the port scan around an advertised fresh mapping base.
    pub easy_sym_scan_window: u16,
    /// Candidate ports probed per 100ms tick of the scan.
    pub easy_sym_scan_ports_per_tick: usize,
    /// Upper bound on candidates produced by one prediction pass.
    pub max_predicted_ports: usize,
    /// Lower bound on the random hard-symmetric scan per round.
    pub max_k1_for_random_hard_sym: u32,
    /// Inclusive lower bound of the random hard-symmetric ports-per-round range.
    pub hard_sym_scan_min: u32,
    /// Inclusive upper bound of the random hard-symmetric ports-per-round range.
    pub hard_sym_scan_max: u32,
    /// Rendezvous lead: how long the responder waits before scanning so the two
    /// sides' send windows overlap (both-symmetric only). 0 disables the wait.
    pub rendezvous_lead_ms: u32,
    /// Number of fast synchronous sweep rounds before handing off to the
    /// bounded background retry loop (ported P2WLAN `probe_loop`).
    pub sym_fast_rounds: u32,
    /// Wall-clock interval (ms) between evaluations of "who needs a punch".
    /// The historical EasyTier value is 5000; aggressive lowers it so a punch
    /// is discovered sooner.
    pub loop_interval_ms: u64,
    /// The first-send backoff sequence (ms) applied before each punch attempt.
    /// The historical EasyTier sequence is `[1000, 1000, 2000, ...]`; aggressive
    /// starts at 0 so the first packet fires immediately.
    pub punch_backoff_ms: &'static [u64],
}

impl PunchTuning {
    /// Historical EasyTier values. This is the default and preserves behavior.
    pub const fn balanced() -> Self {
        Self {
            hard_sym_socket_count: 84,
            both_easy_sym_socket_count: 25,
            easy_sym_scan_window: super::common::EASY_SYM_SCAN_WINDOW,
            easy_sym_scan_ports_per_tick: super::common::EASY_SYM_SCAN_PORTS_PER_TICK,
            max_predicted_ports: 48,
            max_k1_for_random_hard_sym: 180,
            hard_sym_scan_min: 600,
            hard_sym_scan_max: 800,
            rendezvous_lead_ms: 300,
            sym_fast_rounds: 4,
            loop_interval_ms: 5000,
            punch_backoff_ms: &[1000, 1000, 2000, 4000, 4000, 8000, 8000, 16000, 64000],
        }
    }

    /// Smallest footprint: for networks that flag or throttle port scanning.
    pub const fn conservative() -> Self {
        Self {
            hard_sym_socket_count: 32,
            both_easy_sym_socket_count: 12,
            easy_sym_scan_window: 128,
            easy_sym_scan_ports_per_tick: 12,
            max_predicted_ports: 24,
            max_k1_for_random_hard_sym: 120,
            hard_sym_scan_min: 300,
            hard_sym_scan_max: 500,
            rendezvous_lead_ms: 150,
            sym_fast_rounds: 3,
            loop_interval_ms: 5000,
            punch_backoff_ms: &[1000, 1000, 2000, 4000, 4000, 8000, 8000, 16000, 64000],
        }
    }

    /// Largest footprint (OpenP2P-scale): best odds on hard symmetric NATs.
    pub const fn aggressive() -> Self {
        Self {
            hard_sym_socket_count: 256,
            both_easy_sym_socket_count: 64,
            easy_sym_scan_window: 512,
            easy_sym_scan_ports_per_tick: 48,
            max_predicted_ports: 96,
            max_k1_for_random_hard_sym: 300,
            hard_sym_scan_min: 1000,
            hard_sym_scan_max: 1200,
            rendezvous_lead_ms: 500,
            sym_fast_rounds: 6,
            loop_interval_ms: 1000,
            punch_backoff_ms: &[0, 500, 1000, 2000, 2000, 4000, 4000, 8000],
        }
    }

    pub const fn for_intensity(intensity: PunchIntensity) -> Self {
        match intensity {
            PunchIntensity::Conservative => Self::conservative(),
            PunchIntensity::Balanced => Self::balanced(),
            PunchIntensity::Aggressive => Self::aggressive(),
        }
    }
}

impl Default for PunchTuning {
    fn default() -> Self {
        Self::balanced()
    }
}

/// Process-wide intensity, set once at startup (config/CLI) and read by the
/// default constructors of the punch connector/server. Unset = `Balanced`,
/// i.e. the historical behavior.
static GLOBAL_INTENSITY: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(INTENSITY_BALANCED);

const INTENSITY_CONSERVATIVE: u8 = 0;
const INTENSITY_BALANCED: u8 = 1;
const INTENSITY_AGGRESSIVE: u8 = 2;

impl PunchIntensity {
    fn as_u8(self) -> u8 {
        match self {
            PunchIntensity::Conservative => INTENSITY_CONSERVATIVE,
            PunchIntensity::Balanced => INTENSITY_BALANCED,
            PunchIntensity::Aggressive => INTENSITY_AGGRESSIVE,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            INTENSITY_CONSERVATIVE => PunchIntensity::Conservative,
            INTENSITY_AGGRESSIVE => PunchIntensity::Aggressive,
            _ => PunchIntensity::Balanced,
        }
    }
}

/// Set the process-wide punch intensity. Intended to be called once at startup
/// from configuration. Invalid/unset values fall back to `Balanced`.
pub fn set_global_intensity(intensity: PunchIntensity) {
    GLOBAL_INTENSITY.store(intensity.as_u8(), std::sync::atomic::Ordering::Relaxed);
    // Widen the concurrent public-listener budget with the scan intensity so a
    // hard-symmetric trial can hold more listener sockets at once.
    let listeners = match intensity {
        PunchIntensity::Conservative => 2,
        PunchIntensity::Balanced => {
            super::punch_listener::DEFAULT_MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS
        }
        PunchIntensity::Aggressive => super::punch_listener::MAX_PUBLIC_UDP_HOLE_PUNCH_LISTENERS,
    };
    super::punch_listener::set_max_public_listeners(listeners);
}

/// The current process-wide intensity.
pub fn global_intensity() -> PunchIntensity {
    PunchIntensity::from_u8(GLOBAL_INTENSITY.load(std::sync::atomic::Ordering::Relaxed))
}

/// The tuning derived from the current process-wide intensity. This is what the
/// default constructors use, so a startup `set_global_intensity` reaches every
/// punch path without per-peer plumbing.
pub fn global_tuning() -> PunchTuning {
    PunchTuning::for_intensity(global_intensity())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_balanced() {
        assert_eq!(PunchTuning::default(), PunchTuning::balanced());
        assert_eq!(PunchIntensity::default(), PunchIntensity::Balanced);
    }

    #[test]
    fn intensity_presets_are_ordered() {
        let c = PunchTuning::for_intensity(PunchIntensity::Conservative);
        let b = PunchTuning::for_intensity(PunchIntensity::Balanced);
        let a = PunchTuning::for_intensity(PunchIntensity::Aggressive);
        assert!(c.hard_sym_socket_count <= b.hard_sym_socket_count);
        assert!(b.hard_sym_socket_count <= a.hard_sym_socket_count);
        assert!(c.easy_sym_scan_window <= b.easy_sym_scan_window);
        assert!(b.easy_sym_scan_window <= a.easy_sym_scan_window);
        assert!(c.hard_sym_scan_max <= b.hard_sym_scan_max);
        assert!(b.hard_sym_scan_max <= a.hard_sym_scan_max);
    }

    #[test]
    fn balanced_matches_historical_constants() {
        let t = PunchTuning::balanced();
        assert_eq!(t.hard_sym_socket_count, 84);
        assert_eq!(t.both_easy_sym_socket_count, 25);
        assert_eq!(t.easy_sym_scan_window, 256);
        assert_eq!(t.easy_sym_scan_ports_per_tick, 24);
        assert_eq!(t.max_k1_for_random_hard_sym, 180);
        assert_eq!((t.hard_sym_scan_min, t.hard_sym_scan_max), (600, 800));
    }

    #[test]
    fn rendezvous_lead_is_bounded_and_present() {
        for t in [
            PunchTuning::conservative(),
            PunchTuning::balanced(),
            PunchTuning::aggressive(),
        ] {
            // A rendezvous lead exists but never approaches the 5s server cap.
            assert!(t.rendezvous_lead_ms > 0);
            assert!(t.rendezvous_lead_ms <= 1000);
        }
    }
}
