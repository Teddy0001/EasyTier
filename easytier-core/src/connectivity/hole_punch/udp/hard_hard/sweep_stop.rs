//! Stop conditions for a multi-wave Hard↔Hard birthday sweep.
//!
//! Ported from P2WLAN's `udp/birthday.rs::hard_hard_birthday_stop_reason`.
//!
//! The daemon version queries `PeerManager` for eight pieces of live state. Here
//! that state is expressed as a small trait so the decision stays a pure,
//! unit-testable function while the connector supplies the real answers.
//!
//! The reason this matters: a birthday sweep runs several waves. Without these
//! checks it keeps blasting packets after the peer is already reachable, after
//! the network changed, or after the session was retired — wasting the NAT's
//! port budget and delaying convergence.

#![allow(dead_code)]

/// Why a sweep should stop early.
///
/// Every variant maps onto one upstream string so logs and gates stay
/// comparable across the two codebases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepStopReason {
    /// A different attempt already won this session token.
    WinnerSelected,
    /// The pair is fundamentally prepared (handshake closed).
    PairPrepared,
    /// Direct connectivity is already confirmed.
    DirectConfirmed,
    /// The local network generation advanced.
    NetworkGenerationChanged,
    /// The peer session was replaced.
    PeerSessionChanged,
    /// The peer's candidate epoch advanced.
    CandidateEpochChanged,
    /// Local or remote profile generation changed.
    ProfileGenerationChanged,
    /// This session token was retired.
    SessionRetired,
    /// A different path committed direct connectivity.
    DirectCommitSeqChanged,
}

impl SweepStopReason {
    /// The upstream label, used verbatim in logs.
    pub fn label(self) -> &'static str {
        match self {
            Self::WinnerSelected => "winner_selected",
            Self::PairPrepared => "pair_prepared",
            Self::DirectConfirmed => "direct_confirmed",
            Self::NetworkGenerationChanged => "network_generation_changed",
            Self::PeerSessionChanged => "peer_session_changed",
            Self::CandidateEpochChanged => "candidate_epoch_changed",
            Self::ProfileGenerationChanged => "profile_generation_changed",
            Self::SessionRetired => "session_retired",
            Self::DirectCommitSeqChanged => "direct_commit_seq_changed",
        }
    }

    /// Whether the stop means the punch succeeded (as opposed to going stale).
    ///
    /// A successful stop must not be reported as a failure: the peer is
    /// reachable, just not via this sweep.
    pub fn is_success(self) -> bool {
        matches!(
            self,
            Self::WinnerSelected | Self::PairPrepared | Self::DirectConfirmed
        )
    }
}

/// The fence values captured when a sweep started.
///
/// A sweep compares these against the live values from [`SweepState`]; any
/// difference means the world moved and the sweep is stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SweepFence {
    pub network_generation: u64,
    pub peer_session_generation: u64,
    pub remote_candidate_epoch: u64,
    pub local_profile_generation: u64,
    pub remote_profile_generation: u64,
    pub direct_commit_seq: Option<u64>,
}

/// Live state the stop decision needs, supplied by the connector.
///
/// Kept as a trait rather than a struct of closures so tests can implement a
/// negligible fake and the connector keeps owning the real queries.
pub trait SweepState {
    /// Another attempt already won this token.
    fn winner_selected(&self) -> bool;
    /// The pair completed its handshake and can stop sweeping.
    fn pair_prepared(&self) -> bool;
    /// Direct connectivity is already confirmed.
    fn direct_confirmed(&self) -> bool;
    /// Current local network generation.
    fn network_generation(&self) -> u64;
    /// Whether `generation` is still this peer's session generation.
    fn peer_session_is_current(&self, generation: u64) -> bool;
    /// Current remote candidate epoch.
    fn remote_candidate_epoch(&self) -> u64;
    /// Current local/remote profile generations.
    fn profile_generations(&self) -> (u64, u64);
    /// Whether the session token is still live.
    fn session_is_current(&self) -> bool;
    /// Current direct-commit sequence.
    fn direct_commit_seq(&self) -> Option<u64>;
}

/// Decide whether the sweep must stop, mirroring upstream ordering.
///
/// Order matters: a success reason must win over a staleness reason, so a
/// peer that became reachable is reported as success even if, in the same
/// instant, its generation also advanced.
pub fn sweep_stop_reason<S: SweepState + ?Sized>(
    state: &S,
    fence: &SweepFence,
) -> Option<SweepStopReason> {
    // Success conditions first.
    if state.winner_selected() {
        return Some(SweepStopReason::WinnerSelected);
    }
    if state.pair_prepared() {
        return Some(SweepStopReason::PairPrepared);
    }
    if state.direct_confirmed() {
        return Some(SweepStopReason::DirectConfirmed);
    }
    // Then staleness, in the same order as upstream.
    if state.network_generation() != fence.network_generation {
        return Some(SweepStopReason::NetworkGenerationChanged);
    }
    if !state.peer_session_is_current(fence.peer_session_generation) {
        return Some(SweepStopReason::PeerSessionChanged);
    }
    if state.remote_candidate_epoch() != fence.remote_candidate_epoch {
        return Some(SweepStopReason::CandidateEpochChanged);
    }
    if state.profile_generations()
        != (
            fence.local_profile_generation,
            fence.remote_profile_generation,
        )
    {
        return Some(SweepStopReason::ProfileGenerationChanged);
    }
    if !state.session_is_current() {
        return Some(SweepStopReason::SessionRetired);
    }
    if state.direct_commit_seq() != fence.direct_commit_seq {
        return Some(SweepStopReason::DirectCommitSeqChanged);
    }
    None
}

/// Convenience wrapper: stop only when the sweep should end before its waves.
pub fn should_stop_before_wave<S: SweepState + ?Sized>(
    state: &S,
    fence: &SweepFence,
    wave: usize,
) -> Option<SweepStopReason> {
    // The first wave always runs: there is no prior send to be redundant with.
    if wave == 0 {
        return None;
    }
    sweep_stop_reason(state, fence)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fully-current state that never stops.
    #[derive(Default)]
    struct Fake {
        winner: bool,
        prepared: bool,
        direct: bool,
        network_generation: u64,
        peer_generation_ok: bool,
        candidate_epoch: u64,
        profiles: (u64, u64),
        session_current: bool,
        commit_seq: Option<u64>,
    }

    impl Fake {
        /// The neutral state: matches `fence()` so nothing is stale.
        fn current() -> Self {
            Self {
                peer_generation_ok: true,
                session_current: true,
                ..Self::default()
            }
        }
    }

    impl SweepState for Fake {
        fn winner_selected(&self) -> bool {
            self.winner
        }
        fn pair_prepared(&self) -> bool {
            self.prepared
        }
        fn direct_confirmed(&self) -> bool {
            self.direct
        }
        fn network_generation(&self) -> u64 {
            self.network_generation
        }
        fn peer_session_is_current(&self, _generation: u64) -> bool {
            self.peer_generation_ok
        }
        fn remote_candidate_epoch(&self) -> u64 {
            self.candidate_epoch
        }
        fn profile_generations(&self) -> (u64, u64) {
            self.profiles
        }
        fn session_is_current(&self) -> bool {
            self.session_current
        }
        fn direct_commit_seq(&self) -> Option<u64> {
            self.commit_seq
        }
    }

    fn fence() -> SweepFence {
        SweepFence {
            network_generation: 0,
            peer_session_generation: 0,
            remote_candidate_epoch: 0,
            local_profile_generation: 0,
            remote_profile_generation: 0,
            direct_commit_seq: None,
        }
    }

    #[test]
    fn current_state_never_stops() {
        assert_eq!(sweep_stop_reason(&Fake::current(), &fence()), None);
    }

    #[test]
    fn success_reasons_win_over_staleness() {
        // A peer that became reachable must be reported as success even if its
        // generations also moved in the same instant.
        let mut state = Fake::current();
        state.direct = true;
        state.network_generation = 99;
        state.session_current = false;
        assert_eq!(
            sweep_stop_reason(&state, &fence()),
            Some(SweepStopReason::DirectConfirmed)
        );
        assert!(SweepStopReason::DirectConfirmed.is_success());
    }

    #[test]
    fn each_success_reason_is_detected() {
        for (mutate, expected) in [
            (
                (|s: &mut Fake| s.winner = true) as fn(&mut Fake),
                SweepStopReason::WinnerSelected,
            ),
            (
                (|s: &mut Fake| s.prepared = true) as fn(&mut Fake),
                SweepStopReason::PairPrepared,
            ),
            (
                (|s: &mut Fake| s.direct = true) as fn(&mut Fake),
                SweepStopReason::DirectConfirmed,
            ),
        ] {
            let mut state = Fake::current();
            mutate(&mut state);
            assert_eq!(sweep_stop_reason(&state, &fence()), Some(expected));
        }
    }

    /// One mutation plus the reason it must produce.
    type StalenessCase = (fn(&mut Fake), SweepStopReason);

    #[test]
    fn each_staleness_reason_is_detected_in_order() {
        let cases: Vec<StalenessCase> = vec![
            (
                (|s: &mut Fake| s.network_generation = 7) as fn(&mut Fake),
                SweepStopReason::NetworkGenerationChanged,
            ),
            (
                (|s: &mut Fake| s.peer_generation_ok = false) as fn(&mut Fake),
                SweepStopReason::PeerSessionChanged,
            ),
            (
                (|s: &mut Fake| s.candidate_epoch = 3) as fn(&mut Fake),
                SweepStopReason::CandidateEpochChanged,
            ),
            (
                (|s: &mut Fake| s.profiles = (2, 0)) as fn(&mut Fake),
                SweepStopReason::ProfileGenerationChanged,
            ),
            (
                (|s: &mut Fake| s.session_current = false) as fn(&mut Fake),
                SweepStopReason::SessionRetired,
            ),
            (
                (|s: &mut Fake| s.commit_seq = Some(5)) as fn(&mut Fake),
                SweepStopReason::DirectCommitSeqChanged,
            ),
        ];
        for (mutate, expected) in cases {
            let mut state = Fake::current();
            mutate(&mut state);
            assert_eq!(sweep_stop_reason(&state, &fence()), Some(expected));
            assert!(!expected.is_success(), "{expected:?} must not be a success");
        }
    }

    #[test]
    fn first_wave_always_runs() {
        let mut state = Fake::current();
        state.direct = true;
        // Even a stopped-looking state must let wave 0 fire.
        assert_eq!(should_stop_before_wave(&state, &fence(), 0), None);
        assert_eq!(
            should_stop_before_wave(&state, &fence(), 1),
            Some(SweepStopReason::DirectConfirmed)
        );
    }

    #[test]
    fn labels_match_upstream_wire_strings() {
        assert_eq!(SweepStopReason::WinnerSelected.label(), "winner_selected");
        assert_eq!(SweepStopReason::PairPrepared.label(), "pair_prepared");
        assert_eq!(SweepStopReason::DirectConfirmed.label(), "direct_confirmed");
        assert_eq!(
            SweepStopReason::NetworkGenerationChanged.label(),
            "network_generation_changed"
        );
        assert_eq!(
            SweepStopReason::PeerSessionChanged.label(),
            "peer_session_changed"
        );
        assert_eq!(
            SweepStopReason::CandidateEpochChanged.label(),
            "candidate_epoch_changed"
        );
        assert_eq!(
            SweepStopReason::ProfileGenerationChanged.label(),
            "profile_generation_changed"
        );
        assert_eq!(SweepStopReason::SessionRetired.label(), "session_retired");
        assert_eq!(
            SweepStopReason::DirectCommitSeqChanged.label(),
            "direct_commit_seq_changed"
        );
    }
}
