//! Adaptive symmetric-NAT port prediction.
//!
//! Ported from P2WLAN's `client/nat/src/adaptive.rs` + `mapping.rs` helpers
//! (`modular_difference` / `modular_add` / `dominant_step`). It refines the
//! stride a peer's allocator is walking and widens the candidate window when
//! the peer's fresh mappings walk backwards.
//!
//! Two stateful helpers are fused:
//! - [`StepLearner`]: dual-channel EWMA over (A) the peer-advertised stride and
//!   (B) the mode of observed per-request port deltas.
//! - [`ReverseDetector`]: sign analysis of consecutive observed ports.
//!
//! Neither is a model on its own; [`LearnedPortPredictor`] combines them into a
//! concrete candidate list around a known base port.

use std::collections::VecDeque;

/// Rolling window (in observations) over which the diff channel computes its
/// mode (P2WLAN `StepLearner(mode_window=8)`).
const DIFF_MODE_WINDOW: usize = 8;

/// Bounded ring of raw observed deltas.
const DIFF_BUFFER: usize = 32;

/// Bounded ring of observed peer ports kept for direction detection.
const PORT_BUFFER: usize = 32;

/// Max candidates produced by one prediction pass (bounds burst size).
/// The effective bound is [`crate::connectivity::hole_punch::udp::tuning::PunchTuning::max_predicted_ports`];
/// this is only the compile-time fallback used where no tuning is threaded.
/// Kept equal to P2WLAN's `mapping::MAX_PREDICTED_PORTS` so both predictors
/// share one default cap.
pub const MAX_PREDICTED_PORTS: usize = 24;

/// Wrap-normalised forward difference `b - a` over the 16-bit port ring.
///
/// `65535 -> 1` yields `+2`; `1 -> 65535` yields `-2`. Result is in
/// `[-32768, 32767]`.
pub fn modular_difference(a: u16, b: u16) -> i16 {
    let raw = i32::from(b) - i32::from(a);
    if raw > 32767 {
        (raw - 65536) as i16
    } else if raw < -32768 {
        (raw + 65536) as i16
    } else {
        raw as i16
    }
}

/// Apply a signed `step` to `port` over the 16-bit port ring (P2WLAN-faithful,
/// ring size 65536). The result may be 0 at the boundary; callers filter it.
pub fn modular_add(port: u16, step: i16) -> u16 {
    ((i64::from(port) + i64::from(step)).rem_euclid(65_536)) as u16
}

/// The direction a peer's fresh mappings are walking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DirectionPattern {
    /// Advancing, or too few samples to tell (safe default).
    #[default]
    Forward,
    /// Walking backwards (allocator recycling down) — widen the window.
    Reverse,
    /// Mixed signs — no single direction is trustworthy.
    Mixed,
}

impl DirectionPattern {
    pub fn as_str(self) -> &'static str {
        match self {
            DirectionPattern::Forward => "forward",
            DirectionPattern::Reverse => "reverse",
            DirectionPattern::Mixed => "mixed",
        }
    }
}

/// Learns the peer's fresh-mapping stride across observations.
#[derive(Debug)]
pub struct StepLearner {
    advert_est: Option<f64>,
    diff_est: Option<f64>,
    diffs: VecDeque<i16>,
    estimate: Option<i16>,
    confidence: f64,
    revision_count: u32,
}

impl Default for StepLearner {
    fn default() -> Self {
        Self::new()
    }
}

impl StepLearner {
    /// Weight of the peer-advertised channel (authoritative).
    pub const ALPHA_ADVERT: f64 = 0.6;
    /// Weight of the observed-diff channel.
    pub const ALPHA_DIFF: f64 = 0.4;

    pub fn new() -> Self {
        Self {
            advert_est: None,
            diff_est: None,
            diffs: VecDeque::with_capacity(DIFF_BUFFER),
            estimate: None,
            confidence: 0.0,
            revision_count: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Fold one observed signed port delta (0 carries no stride info).
    pub fn observe_diff(&mut self, diff: i16) {
        if diff == 0 {
            return;
        }
        self.diffs.push_back(diff);
        if self.diffs.len() > DIFF_BUFFER {
            self.diffs.pop_front();
        }
        let start = self.diffs.len().saturating_sub(DIFF_MODE_WINDOW);
        let window: Vec<i16> = self.diffs.iter().skip(start).copied().collect();
        let Some((mode, coverage)) = Self::mode(&window) else {
            return;
        };
        let smoothed = match self.diff_est {
            None => mode as f64,
            Some(prev) => Self::ALPHA_DIFF * mode as f64 + (1.0 - Self::ALPHA_DIFF) * prev,
        };
        self.diff_est = Some(smoothed);
        self.recompute(Some(coverage));
    }

    /// Fold one signed advertised stride.
    ///
    /// Faithful P2WLAN port; exercised by the learner goldens and reached in
    /// production via [`LearnedPortPredictor::observe_advertised_step`].
    ///
    /// Non-algorithm: P2WLAN never calls this in production (peer numeric
    /// stride is not on the wire). Governance/② layer.
    #[allow(dead_code)]
    pub fn observe_advertised(&mut self, step: i16) {
        if step == 0 {
            return;
        }
        let smoothed = match self.advert_est {
            None => step as f64,
            Some(prev) => Self::ALPHA_ADVERT * step as f64 + (1.0 - Self::ALPHA_ADVERT) * prev,
        };
        self.advert_est = Some(smoothed);
        self.recompute(None);
    }

    pub fn estimate(&self) -> Option<i16> {
        self.estimate
    }

    pub fn confidence(&self) -> f64 {
        self.confidence
    }

    pub fn revision_count(&self) -> u32 {
        self.revision_count
    }

    fn mode(values: &[i16]) -> Option<(i16, f64)> {
        let (mode, count) = values
            .iter()
            .fold(None, |best: Option<(i16, usize)>, &value| {
                let count = values.iter().filter(|other| **other == value).count();
                match best {
                    None => Some((value, count)),
                    Some((_, candidate_count)) if count > candidate_count => Some((value, count)),
                    _ => best,
                }
            })?;
        Some((mode, count as f64 / values.len() as f64))
    }

    fn recompute(&mut self, diff_cov: Option<f64>) {
        let (a, b) = (self.advert_est, self.diff_est);
        let est = match (a, b) {
            (Some(a), Some(b)) => Some(Self::ALPHA_ADVERT * a + Self::ALPHA_DIFF * b),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some(est) = est else {
            return;
        };
        let new = est.round() as i16;
        if self.estimate != Some(new) {
            self.revision_count = self.revision_count.saturating_add(1);
        }
        self.estimate = Some(new);
        if let Some(cov) = diff_cov {
            self.confidence = cov.clamp(0.0, 1.0);
        }
    }
}

/// Detects whether a peer's fresh mappings advance, reverse or oscillate.
#[derive(Debug)]
pub struct ReverseDetector {
    window: usize,
    ports: VecDeque<u16>,
    pattern: DirectionPattern,
}

impl Default for ReverseDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl ReverseDetector {
    pub fn new() -> Self {
        Self {
            window: DIFF_MODE_WINDOW,
            ports: VecDeque::with_capacity(PORT_BUFFER),
            pattern: DirectionPattern::Forward,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Record one observed peer port (in allocation order) and reclassify.
    pub fn observe_port(&mut self, port: u16) {
        self.ports.push_back(port);
        if self.ports.len() > PORT_BUFFER {
            self.ports.pop_front();
        }
        if self.ports.len() < 3 {
            return;
        }
        let ports: Vec<u16> = self.ports.iter().copied().collect();
        let mut signs: Vec<i8> = Vec::with_capacity(ports.len() - 1);
        let mut prev = ports[0];
        for current in ports.iter().skip(1) {
            let difference = modular_difference(prev, *current);
            if difference != 0 {
                signs.push(if difference > 0 { 1 } else { -1 });
            }
            prev = *current;
        }
        if signs.is_empty() {
            self.pattern = DirectionPattern::Forward;
            return;
        }
        let recent = &signs[signs.len().saturating_sub(self.window)..];
        let pos = recent.iter().filter(|&&sign| sign > 0).count();
        let neg = recent.iter().filter(|&&sign| sign < 0).count();
        self.pattern = if pos > 0 && neg > 0 {
            DirectionPattern::Mixed
        } else if neg > 0 && neg >= pos {
            DirectionPattern::Reverse
        } else {
            DirectionPattern::Forward
        };
    }

    pub fn pattern(&self) -> DirectionPattern {
        self.pattern
    }

    /// One window wider when the peer is allocating in reverse.
    pub fn suggest_window(&self, w: u8) -> u8 {
        if self.pattern == DirectionPattern::Reverse {
            w.saturating_add(1)
        } else {
            w
        }
    }
}

/// Combines the stride learner and direction detector into candidates around a
/// known base port.
#[derive(Debug, Default)]
pub struct LearnedPortPredictor {
    learner: StepLearner,
    direction: ReverseDetector,
    last_base: Option<u16>,
}

impl LearnedPortPredictor {
    pub fn new() -> Self {
        Self {
            learner: StepLearner::new(),
            direction: ReverseDetector::new(),
            last_base: None,
        }
    }

    pub fn reset(&mut self) {
        self.learner.reset();
        self.direction.reset();
        self.last_base = None;
    }

    /// Observe the peer's freshly advertised base port (allocation order).
    /// Successive bases feed both the learned **stride length** (the magnitude;
    /// direction is owned by [`ReverseDetector`]) and the direction.
    pub fn observe_base(&mut self, base: u16) {
        if let Some(prev) = self.last_base {
            let diff = modular_difference(prev, base).unsigned_abs() as i16;
            self.learner.observe_diff(diff);
        }
        self.last_base = Some(base);
        self.direction.observe_port(base);
    }

    /// Candidate ports around `base`, most-likely first.
    ///
    /// Wired through [`LearnedPortPredictor`]; kept public as a faithful port.
    ///
    /// Non-algorithm: P2WLAN never calls this in production. Governance/② layer.
    #[allow(dead_code)]
    pub fn observe_advertised_step(&mut self, step: i16) {
        self.learner.observe_advertised(step);
    }

    pub fn estimate(&self) -> Option<i16> {
        self.learner.estimate()
    }

    /// Learner confidence in `[0, 1]` (delegates to [`StepLearner`]).
    pub fn confidence(&self) -> f64 {
        self.learner.confidence()
    }

    /// How many authoritative revisions the learner has absorbed.
    pub fn revision_count(&self) -> u32 {
        self.learner.revision_count()
    }

    pub fn direction(&self) -> DirectionPattern {
        self.direction.pattern()
    }

    /// Candidate ports around `base`, most-likely first.
    ///
    /// The **direction** comes from [`ReverseDetector`] (reverse ⇒ walk
    /// downward, otherwise follow `is_incremental`); the **stride length** comes
    /// from [`StepLearner`] (falling back to 1). The window widens by one when
    /// the peer is allocating in reverse. `base` is always first so a correct
    /// base wins immediately, and the opposite direction is emitted as a hedge.
    pub fn candidates(&self, base: u16, is_incremental: bool, window: u16) -> Vec<u16> {
        let mut out = Vec::with_capacity(MAX_PREDICTED_PORTS);
        push_unique(&mut out, base);
        let window = self
            .direction
            .suggest_window(window.min(u8::MAX as u16) as u8) as u16;
        let step_mag: i64 = self
            .learner
            .estimate()
            .map(|s| s.unsigned_abs() as i64)
            .filter(|s| *s != 0)
            .unwrap_or(1);
        let primary_sign: i64 = match self.direction.pattern() {
            DirectionPattern::Reverse => -1,
            _ => {
                if is_incremental {
                    1
                } else {
                    -1
                }
            }
        };
        for k in 1..=i64::from(window) {
            if out.len() >= MAX_PREDICTED_PORTS {
                break;
            }
            let delta = (primary_sign * k * step_mag)
                .clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
            push_unique(&mut out, modular_add(base, delta));
            if out.len() >= MAX_PREDICTED_PORTS {
                break;
            }
            push_unique(&mut out, modular_add(base, -delta));
        }
        out
    }
}

fn push_unique(out: &mut Vec<u16>, port: u16) {
    if port >= 1 && !out.contains(&port) {
        out.push(port);
    }
}

/// Rolling history of a peer's freshly advertised base ports (in allocation
/// order), modeled with the ported P2WLAN [`super::port_model`] classifier.
///
/// The model is the primary hypothesis: it distinguishes a fixed stride, a
/// noisy-but-monotonic CGNAT, a periodic allocator and a high-entropy one. When
/// the model cannot be trusted (too few samples, mixed direction), it falls
/// back to the learned stride/direction of [`LearnedPortPredictor`], preserving
/// the previous behavior.
#[derive(Debug)]
pub struct ModeledPortPredictor {
    bases: VecDeque<u16>,
    learner: LearnedPortPredictor,
}

/// Bounded ring of observed base ports kept for the mapping model.
const BASE_HISTORY: usize = 32;

impl Default for ModeledPortPredictor {
    fn default() -> Self {
        Self::new()
    }
}

impl ModeledPortPredictor {
    pub fn new() -> Self {
        Self {
            bases: VecDeque::with_capacity(BASE_HISTORY),
            learner: LearnedPortPredictor::new(),
        }
    }

    /// Clear the modelled history and the learner (network change / reconnect).
    ///
    /// B5: reached via `UdpBothEasySymPunchClient::reset_predictor` (the hook
    /// was previously only on the sym-to-cone client, so this one had no
    /// caller and the `allow` was stale).
    pub fn reset(&mut self) {
        self.bases.clear();
        self.learner.reset();
    }

    /// Record a peer's freshly advertised base port (allocation order).
    pub fn observe_base(&mut self, base: u16) {
        self.bases.push_back(base);
        if self.bases.len() > BASE_HISTORY {
            self.bases.pop_front();
        }
        self.learner.observe_base(base);
    }

    /// Candidate ports around `base`, most-likely first.
    ///
    /// `base` is always first so a correct base wins immediately. When the model
    /// over the observed base sequence is predictable, its ranked distribution
    /// drives the order; otherwise the learned predictor's window is used.
    pub fn candidates(&self, base: u16, is_incremental: bool, window: u16) -> Vec<u16> {
        let mut out = Vec::with_capacity(MAX_PREDICTED_PORTS + 1);
        push_unique(&mut out, base);

        let sequence: Vec<u16> = self.bases.iter().copied().collect();
        let model = super::port_model::build_model(&sequence, None, 0);
        if model.kind.is_predictable() {
            for candidate in super::port_model::predict_ports(&model, base) {
                push_unique(&mut out, candidate.port);
            }
            if out.len() > 1 {
                return out;
            }
        }

        for port in self.learner.candidates(base, is_incremental, window) {
            push_unique(&mut out, port);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modular_difference_wraps() {
        assert_eq!(modular_difference(65535, 1), 2);
        assert_eq!(modular_difference(1, 65535), -2);
        assert_eq!(modular_difference(100, 102), 2);
        assert_eq!(modular_difference(102, 100), -2);
    }

    #[test]
    fn modular_add_wraps() {
        assert_eq!(modular_add(65535, 2), 1);
        assert_eq!(modular_add(1, -2), 65535);
        assert_eq!(modular_add(1, -1), 0);
        assert_eq!(modular_add(30000, 2), 30002);
    }

    #[test]
    fn learner_uses_advertised_channel_when_alone() {
        let mut l = StepLearner::new();
        l.observe_advertised(4);
        assert_eq!(l.estimate(), Some(4));
    }

    #[test]
    fn learner_fuses_both_channels() {
        // advert=4 (0.6), diff mode=2 (0.4) -> 0.6*4 + 0.4*2 = 3.2 -> 3
        let mut l = StepLearner::new();
        l.observe_advertised(4);
        for _ in 0..3 {
            l.observe_diff(2);
        }
        assert_eq!(l.estimate(), Some(3));
    }

    #[test]
    fn reverse_detector_classifies_direction() {
        let mut d = ReverseDetector::new();
        for p in [100, 102, 104, 106] {
            d.observe_port(p);
        }
        assert_eq!(d.pattern(), DirectionPattern::Forward);

        let mut d = ReverseDetector::new();
        for p in [106, 104, 102, 100] {
            d.observe_port(p);
        }
        assert_eq!(d.pattern(), DirectionPattern::Reverse);
        assert_eq!(d.suggest_window(4), 5);

        let mut d = ReverseDetector::new();
        for p in [100, 102, 100, 102] {
            d.observe_port(p);
        }
        assert_eq!(d.pattern(), DirectionPattern::Mixed);
    }

    #[test]
    fn predictor_without_stride_matches_interleaved_window() {
        let p = LearnedPortPredictor::new();
        let cands = p.candidates(30000, true, 3);
        assert_eq!(cands, vec![30000, 30001, 29999, 30002, 29998, 30003, 29997]);
    }

    #[test]
    fn predictor_with_stride_steps_by_it() {
        let mut p = LearnedPortPredictor::new();
        p.observe_advertised_step(2);
        let cands = p.candidates(30000, true, 4);
        // base first, then +2, -2, +4, -4 (stride 2, forward direction)
        assert_eq!(&cands[..5], &[30000, 30002, 29998, 30004, 29996]);
    }

    #[test]
    fn predictor_reverse_flips_direction_and_widens_window() {
        let mut p = LearnedPortPredictor::new();
        p.observe_advertised_step(2);
        for port in [30010, 30008, 30006, 30004] {
            p.observe_base(port);
        }
        assert_eq!(p.direction(), DirectionPattern::Reverse);
        let cands = p.candidates(30004, true, 3);
        // reverse => primary direction downward, window widened to 4
        assert_eq!(&cands[..3], &[30004, 30002, 30006]);
    }

    #[test]
    fn candidates_are_bounded_and_unique() {
        let p = LearnedPortPredictor::new();
        let cands = p.candidates(1, false, 65535);
        assert!(cands.len() <= MAX_PREDICTED_PORTS);
        let mut seen = std::collections::HashSet::new();
        assert!(cands.iter().all(|c| *c >= 1 && seen.insert(*c)));
    }
}
