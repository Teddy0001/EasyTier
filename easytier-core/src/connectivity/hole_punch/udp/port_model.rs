//! NAT port-allocation model and port prediction.
//!
//! Ported from P2WLAN's `client/nat/src/mapping.rs`. EasyTier already probes a
//! peer's fresh mapping base and walks a fixed window around it; that assumes a
//! stride of 1 and no ports skipped by unrelated traffic. A real allocator may
//! step by more than one, walk backwards, or let a shared CGNAT consume ports
//! between two of our probes. This module identifies the allocation *shape* of
//! an observed port sequence and emits a ranked candidate distribution instead
//! of that fixed window.
//!
//! Two views are kept separate (as upstream):
//! - [`PortModelKind`] is the predictor used once a sequence is good enough to
//!   walk;
//! - the caller's admission view lives in [`super::nat_caps`].
//!
//! The helpers [`modular_difference`] / [`modular_add`] and the sequence
//! classifier are byte-faithful to the P2WLAN source; keep them in sync if that
//! source changes.

/// Maximum total predicted candidates emitted by [`predict_ports`].
pub const MAX_PREDICTED_PORTS: usize = 24;

/// Largest same-direction single-sample jump a monotonic allocation window
/// still accepts. Shared CGNATs interleave other subscribers' mappings between
/// our own STUN requests; anything beyond this bound is treated as
/// unpredictable.
pub const MAX_MONOTONIC_WINDOW_JUMP: usize = 512;

/// Wide fallback window emitted for noisy-but-monotonic allocations.
pub const MAX_MONOTONIC_WINDOW_PORTS: usize = 96;

/// Why a sequence could not be modeled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelRejection {
    /// Fewer than three successful samples in send order.
    InsufficientSamples,
    /// Observed public addresses changed mid-batch (network change).
    PublicIpChanged,
    /// The batch was too old to trust.
    BatchStale,
    /// Observations mixed sockets, generations or duplicated sequence numbers.
    InconsistentBatch,
    /// Deltas had no consistent direction/step.
    NoConsistentStep,
    /// Deltas jumped so widely that the sequence is a narrow random range.
    NarrowRandom,
}

/// Identified NAT port-allocation behavior for one batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortModelKind {
    /// Every observed delta is identical and non-zero.
    FixedStep { step: i16 },
    /// Deltas share one direction and stay within a small spread; the median
    /// step is used.
    Linear { step: i16 },
    /// A dominant step with occasional unrelated-mapping deltas.
    NoisyLinear { step: i16 },
    /// Same direction, no exact stride: emit a bounded adjacent-port window.
    MonotonicWindow { direction: i8 },
    /// Deltas repeat with a fixed period (e.g. `+1,-1,+1,-1`).
    Periodic { steps: Vec<i16> },
    /// All observed ports identical: endpoint-independent mapping.
    Stable,
    /// No consistent behavior could be modeled.
    Unpredictable { reason: ModelRejection },
}

impl PortModelKind {
    /// Human-readable label for structured logs.
    pub fn label(&self) -> &'static str {
        match self {
            PortModelKind::FixedStep { .. } => "fixed_step",
            PortModelKind::Linear { .. } => "linear",
            PortModelKind::NoisyLinear { .. } => "noisy_linear",
            PortModelKind::MonotonicWindow { .. } => "monotonic_window",
            PortModelKind::Periodic { .. } => "periodic",
            PortModelKind::Stable => "stable",
            PortModelKind::Unpredictable { .. } => "unpredictable",
        }
    }

    /// Whether the model can be used for a port prediction.
    pub fn is_predictable(&self) -> bool {
        !matches!(self, PortModelKind::Unpredictable { .. })
    }
}

/// The modeled port-allocation behavior of one measurement batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortModel {
    /// Identified behavior.
    pub kind: PortModelKind,
    /// Confidence 0-100 that the next mapping follows the model.
    pub confidence: u8,
    /// Public IP the batch was measured on.
    pub public_ip: Option<std::net::IpAddr>,
    /// Ordered observed ports in send order.
    pub sequence: Vec<u16>,
    /// Modular deltas between consecutive sequence entries.
    pub deltas: Vec<i16>,
    /// Batch start time (monotonic ms) used for freshness checks.
    pub sampled_at_ms: u64,
}

/// One predicted public port in priority order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PredictionCandidate {
    /// Predicted public port.
    pub port: u16,
    /// Priority: 0 is the top-1 model prediction.
    pub rank: u8,
    /// Why this port is in the distribution.
    pub reason: PredictionReason,
}

/// Why a predicted port is proposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PredictionReason {
    /// `last + step`: the direct successor of the final observation.
    TopPrediction,
    /// `last + step*k` for small k: tolerates consumed intermediate mappings.
    SuccessorWindow { distance: u8 },
    /// Wider window used only when model confidence is low.
    LowConfidenceWindow { distance: u8 },
    /// A bounded secondary hypothesis from cross-batch learning.
    LearnedSuccessor { distance: u8 },
    /// A shorter stride compatible with competing allocations in this batch.
    ContentionHypothesis { step: i16, distance: u8 },
    /// Same port again (endpoint-independent mapping).
    StablePort,
    /// Next port of the periodic pattern.
    PeriodicSuccessor { distance: u8 },
}

/// One send-ordered port observation (STUN response from one observer).
///
/// `sequence` is the request send order (0-based). Responses may arrive in any
/// order; the model only trusts the send order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappingObservation {
    /// Send-order sequence number (0, 1, 2, ...).
    pub sequence: u16,
    /// Public (server-reflexive) port the observer reported.
    pub observed_port: u16,
    /// Public IP the observer reported.
    pub observed_ip: std::net::IpAddr,
    /// Monotonic send timestamp in milliseconds.
    pub sent_at_ms: u64,
    /// Monotonic response timestamp in milliseconds (0 == never responded).
    pub responded_at_ms: u64,
}

/// A measurement batch of ordered observations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappingBatch {
    pub observations: Vec<MappingObservation>,
    /// Batch start time (monotonic ms) used for freshness checks.
    pub started_at_ms: u64,
}

impl MappingBatch {
    /// Observed ports in send order (responded observations only).
    pub fn ordered_ports(&self) -> Vec<u16> {
        let mut ordered = self
            .observations
            .iter()
            .filter(|observation| observation.responded_at_ms > 0)
            .collect::<Vec<_>>();
        ordered.sort_by_key(|observation| observation.sequence);
        ordered
            .into_iter()
            .map(|observation| observation.observed_port)
            .collect()
    }

    /// Number of observations that actually returned a mapping.
    pub fn successful_samples(&self) -> usize {
        self.observations
            .iter()
            .filter(|observation| observation.responded_at_ms > 0)
            .count()
    }

    /// The single public IP seen across successful observations.
    pub fn public_ip(&self) -> Option<std::net::IpAddr> {
        let mut ips = self
            .observations
            .iter()
            .filter(|observation| observation.responded_at_ms > 0)
            .map(|observation| observation.observed_ip)
            .collect::<Vec<_>>();
        ips.sort();
        ips.dedup();
        match ips.as_slice() {
            [only] => Some(*only),
            _ => None,
        }
    }

    /// Whether every successful observation saw the same public IP.
    pub fn is_consistent(&self) -> bool {
        self.observations
            .iter()
            .filter(|observation| observation.responded_at_ms > 0)
            .map(|observation| observation.observed_ip)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            <= 1
    }

    /// Whether the batch is still within its trusted age.
    pub fn is_fresh(&self, max_age: std::time::Duration, now_ms: u64) -> bool {
        now_ms >= self.started_at_ms && (now_ms - self.started_at_ms) <= max_age.as_millis() as u64
    }
}

/// Compute the forward signed difference `b - a` with 65536 wrap handling.
///
/// The result lies in `[-32768, 32767]`: a NAT that wraps from port 65535 to
/// port 1 yields `+2`; a step of -2 that wraps from 1 to 65535 yields `-2`.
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

/// Apply `step` to `port` with 65536 wrap handling.
pub fn modular_add(port: u16, step: i16) -> u16 {
    modular_add_wide(port, i64::from(step))
}

/// Preserve the 16-bit allocator ring; multiplication must happen in this wide
/// domain, never saturate an i16 first.
fn modular_add_wide(port: u16, delta: i64) -> u16 {
    (i64::from(port) + delta.rem_euclid(65_536)).rem_euclid(65_536) as u16
}

fn median(deltas: &[i16]) -> i16 {
    let mut sorted = deltas.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}

fn dominant_step(deltas: &[i16]) -> Option<i16> {
    use std::collections::HashMap;
    let mut counts = HashMap::<i16, usize>::new();
    for delta in deltas {
        *counts.entry(*delta).or_default() += 1;
    }
    let mut ranked = counts.into_iter().collect::<Vec<_>>();
    ranked.sort_by(|(left_step, left_count), (right_step, right_count)| {
        right_count
            .cmp(left_count)
            .then_with(|| left_step.unsigned_abs().cmp(&right_step.unsigned_abs()))
    });
    let (step, count) = *ranked.first()?;
    (count >= deltas.len().div_ceil(2)).then_some(step)
}

fn other_deltas_are_multiples(deltas: &[i16], step: i16) -> bool {
    deltas
        .iter()
        .all(|delta| *delta == 0 || delta.checked_rem(step) == Some(0))
}

fn detect_periodic(deltas: &[i16]) -> Option<Vec<i16>> {
    for period in 1..=deltas.len() / 2 {
        let steps = deltas[..period].to_vec();
        if steps.contains(&0) {
            continue;
        }
        if deltas
            .iter()
            .enumerate()
            .all(|(index, delta)| *delta == steps[index % period])
            && deltas.len() > period * 2
        {
            return Some(steps);
        }
    }
    None
}

/// Build the port-allocation model for one send-ordered sequence.
///
/// Rejects inconsistent or non-linear sequences with an explicit reason
/// instead of forcing a prediction.
pub fn build_model(
    sequence: &[u16],
    public_ip: Option<std::net::IpAddr>,
    sampled_at_ms: u64,
) -> PortModel {
    let deltas = sequence
        .windows(2)
        .map(|pair| modular_difference(pair[0], pair[1]))
        .collect::<Vec<_>>();

    if sequence.len() < 3 {
        return PortModel {
            kind: PortModelKind::Unpredictable {
                reason: ModelRejection::InsufficientSamples,
            },
            confidence: 0,
            public_ip,
            sequence: sequence.to_vec(),
            deltas,
            sampled_at_ms,
        };
    }

    if deltas.iter().all(|delta| *delta == 0) {
        return PortModel {
            kind: PortModelKind::Stable,
            confidence: 95,
            public_ip,
            sequence: sequence.to_vec(),
            deltas,
            sampled_at_ms,
        };
    }

    let all_equal = deltas.iter().all(|delta| *delta == deltas[0]);
    if all_equal {
        let step = deltas[0];
        let confidence = if step.unsigned_abs() <= 1024 { 95 } else { 80 };
        return PortModel {
            kind: PortModelKind::FixedStep { step },
            confidence,
            public_ip,
            sequence: sequence.to_vec(),
            deltas,
            sampled_at_ms,
        };
    }

    let positive = deltas.iter().all(|delta| *delta > 0);
    let negative = deltas.iter().all(|delta| *delta < 0);
    let same_direction = positive || negative;
    let min_delta = deltas.iter().copied().min().unwrap_or(0);
    let max_delta = deltas.iter().copied().max().unwrap_or(0);
    let spread = i32::from(max_delta) - i32::from(min_delta);
    if same_direction && spread <= 2 {
        let step = median(&deltas);
        let confidence = 92u8.saturating_sub(spread as u8 * 6);
        return PortModel {
            kind: PortModelKind::Linear { step },
            confidence,
            public_ip,
            sequence: sequence.to_vec(),
            deltas,
            sampled_at_ms,
        };
    }

    if let Some(steps) = detect_periodic(&deltas) {
        return PortModel {
            kind: PortModelKind::Periodic { steps },
            confidence: 85,
            public_ip,
            sequence: sequence.to_vec(),
            deltas,
            sampled_at_ms,
        };
    }

    if let Some(step) = dominant_step(&deltas)
        && step != 0
        && other_deltas_are_multiples(&deltas, step)
    {
        // Every delta must share the dominant step's direction. A shared
        // CGNAT can interleave other flows; same-direction jumps are still
        // predictable, a mixed-direction sequence is not.
        let noisy_same_direction = deltas
            .iter()
            .all(|delta| *delta == 0 || delta.signum() == step.signum());
        if noisy_same_direction {
            let mut majority = 0usize;
            for delta in &deltas {
                if *delta == step {
                    majority += 1;
                }
            }
            if majority * 2 >= deltas.len() {
                return PortModel {
                    kind: PortModelKind::NoisyLinear { step },
                    confidence: 75,
                    public_ip,
                    sequence: sequence.to_vec(),
                    deltas,
                    sampled_at_ms,
                };
            }
        }
    }

    // Real shared CGNATs can consume a variable number of consecutive ports
    // between our sequential STUN requests. Treat only *small* monotonic jumps
    // as a low-confidence adjacent-port window; the bound is the wire/probe cap
    // plus a same-direction burst allowance.
    if same_direction
        && deltas
            .iter()
            .all(|delta| delta.unsigned_abs() as usize <= MAX_MONOTONIC_WINDOW_JUMP)
    {
        let wide = deltas
            .iter()
            .any(|delta| delta.unsigned_abs() as usize > MAX_PREDICTED_PORTS);
        return PortModel {
            kind: PortModelKind::MonotonicWindow {
                direction: if positive { 1 } else { -1 },
            },
            confidence: if wide { 45 } else { 60 },
            public_ip,
            sequence: sequence.to_vec(),
            deltas,
            sampled_at_ms,
        };
    }

    let narrow_random = deltas
        .iter()
        .all(|delta| delta.unsigned_abs() <= 16 && *delta != 0);
    PortModel {
        kind: PortModelKind::Unpredictable {
            reason: if narrow_random {
                ModelRejection::NarrowRandom
            } else {
                ModelRejection::NoConsistentStep
            },
        },
        confidence: 0,
        public_ip,
        sequence: sequence.to_vec(),
        deltas,
        sampled_at_ms,
    }
}

/// Build the model for a measurement batch after validating consistency,
/// freshness and public-IP stability.
pub fn build_model_for_batch(
    batch: &MappingBatch,
    max_age: std::time::Duration,
    now_ms: u64,
) -> Result<PortModel, ModelRejection> {
    if !batch.is_consistent() {
        return Err(ModelRejection::InconsistentBatch);
    }
    if !batch.is_fresh(max_age, now_ms) {
        return Err(ModelRejection::BatchStale);
    }
    let public_ip = batch.public_ip();
    if batch.successful_samples() > 0 && public_ip.is_none() {
        return Err(ModelRejection::PublicIpChanged);
    }
    let sequence = batch.ordered_ports();

    // A sequence gap means a timed-out observer whose request was already sent
    // (and whose NAT mapping was very likely consumed) but whose port was never
    // observed. Differencing across that gap would teach the model a false,
    // inflated step (e.g. a +1 allocator looks like +2). Only a gap-free batch
    // may be modeled directly from its successful ports.
    let successful_sequences: Vec<u16> = batch
        .observations
        .iter()
        .filter(|observation| observation.responded_at_ms > 0)
        .map(|observation| observation.sequence)
        .collect();
    let has_gap = successful_sequences
        .windows(2)
        .any(|window| window[1].saturating_sub(window[0]) > 1);

    let model = if has_gap {
        build_model_from_gapped(batch, public_ip, sequence)
    } else {
        build_model(&sequence, public_ip, batch.started_at_ms)
    };

    if matches!(model.kind, PortModelKind::Unpredictable { .. }) {
        return Err(ModelRejection::NoConsistentStep);
    }
    Ok(model)
}

/// Model a batch whose successful observations contain sequence gaps.
///
/// Only a maximal gap-free run may pin an exact step. When no run is long
/// enough to be trustworthy, downgrade to a direction-only
/// [`PortModelKind::MonotonicWindow`] over the full successful sequence.
fn build_model_from_gapped(
    batch: &MappingBatch,
    public_ip: Option<std::net::IpAddr>,
    successful: Vec<u16>,
) -> PortModel {
    let successful_obs: Vec<&MappingObservation> = batch
        .observations
        .iter()
        .filter(|observation| observation.responded_at_ms > 0)
        .collect();
    let mut runs: Vec<Vec<u16>> = Vec::new();
    let mut previous_sequence: Option<u16> = None;
    for observation in &successful_obs {
        match previous_sequence {
            Some(previous) if observation.sequence.saturating_sub(previous) == 1 => {
                runs.last_mut()
                    .expect("a run always exists after the first push")
                    .push(observation.observed_port);
            }
            _ => runs.push(vec![observation.observed_port]),
        }
        previous_sequence = Some(observation.sequence);
    }

    if let Some(run) = runs
        .iter()
        .filter(|run| run.len() >= 3)
        .max_by_key(|run| run.len())
    {
        let model = build_model(run, public_ip, batch.started_at_ms);
        let forward = model.deltas.iter().filter(|delta| **delta > 0).count();
        let backward = model.deltas.iter().filter(|delta| **delta < 0).count();
        if !(forward > 0 && backward > 0) {
            return model;
        }
    }

    let full_deltas: Vec<i16> = successful
        .windows(2)
        .map(|pair| modular_difference(pair[0], pair[1]))
        .collect();
    let forward = full_deltas.iter().filter(|delta| **delta > 0).count();
    let backward = full_deltas.iter().filter(|delta| **delta < 0).count();
    let kind = if forward > 0 && backward > 0 {
        PortModelKind::Unpredictable {
            reason: ModelRejection::NoConsistentStep,
        }
    } else {
        PortModelKind::MonotonicWindow {
            direction: if backward > 0 { -1 } else { 1 },
        }
    };
    let confidence = match kind {
        PortModelKind::MonotonicWindow { .. } => 60,
        _ => 0,
    };
    PortModel {
        kind,
        confidence,
        public_ip,
        sequence: successful,
        deltas: full_deltas,
        sampled_at_ms: batch.started_at_ms,
    }
}

/// Whether a model's deltas show a burst beyond the small adjacent window.
fn is_wide_monotonic_window(deltas: &[i16]) -> bool {
    deltas
        .iter()
        .any(|delta| delta.unsigned_abs() as usize > MAX_PREDICTED_PORTS)
}

/// Build the rank-ordered candidate distribution for the next mapping.
///
/// `last` is the final observed public port.
pub fn predict_ports(model: &PortModel, last: u16) -> Vec<PredictionCandidate> {
    predict_ports_for_elapsed(model, last, 0, 0)
}

/// Same as [`predict_ports`], with a window that grows with the expected gap
/// between the end of the measurement and the peer's probes.
///
/// A shared CGNAT keeps consuming public ports while we wait for the signal to
/// reach the peer (`gap_ms`). The extra ports are estimated from the
/// consumption rate observed during the measurement: every delta beyond the
/// model step is one unrelated mapping consumed between our own requests.
pub fn predict_ports_for_elapsed(
    model: &PortModel,
    last: u16,
    measurement_span_ms: u64,
    gap_ms: u64,
) -> Vec<PredictionCandidate> {
    generate_candidates(model, last, measurement_span_ms, gap_ms, None, false)
}

/// Extra candidate ports covering the mappings a shared CGNAT will consume
/// between the last STUN response and the peer's probes.
fn extra_window_ports(model: &PortModel, measurement_span_ms: u64, gap_ms: u64) -> usize {
    if measurement_span_ms == 0 || gap_ms == 0 {
        return 0;
    }
    let step = match model.kind {
        PortModelKind::FixedStep { step }
        | PortModelKind::Linear { step }
        | PortModelKind::NoisyLinear { step } => step,
        PortModelKind::MonotonicWindow { .. } => return 0,
        _ => return 0,
    };
    let mut excess_ports = 0u64;
    let step_direction = i64::from(step.signum());
    for delta in &model.deltas {
        let beyond = (i64::from(*delta) - i64::from(step)) * step_direction;
        if beyond > 0 {
            excess_ports += beyond as u64;
        }
    }
    if excess_ports == 0 {
        return 0;
    }
    let rate = excess_ports as f64 / measurement_span_ms.max(1) as f64;
    let extra = (rate * gap_ms as f64).ceil() as usize;
    extra.min(MAX_PREDICTED_PORTS)
}

/// The confidence tier of the linear candidate window. `reverse_window` widens
/// the base tier by one step (to cover backwards allocation drift) and the sum
/// is still capped at [`MAX_PREDICTED_PORTS`].
fn reverse_window_size(base_window: usize, reverse_window: bool) -> usize {
    let base = if reverse_window {
        match base_window {
            6 => 12,
            12 => MAX_PREDICTED_PORTS,
            _ => base_window,
        }
    } else {
        base_window
    };
    base.min(MAX_PREDICTED_PORTS)
}

/// Preserve the current batch as the primary hypothesis. A different,
/// same-direction learned stride contributes at most one slot per three fresh
/// candidates, inside the unchanged total candidate cap. With no estimate, the
/// output is identical to the non-learning predictor.
pub fn predict_ports_with_learning(
    model: &PortModel,
    last: u16,
    measurement_span_ms: u64,
    gap_ms: u64,
    step_estimate: Option<i16>,
    reverse_window: bool,
) -> Vec<PredictionCandidate> {
    let primary = generate_candidates(
        model,
        last,
        measurement_span_ms,
        gap_ms,
        None,
        reverse_window,
    );
    let step = match model.kind {
        PortModelKind::FixedStep { step }
        | PortModelKind::Linear { step }
        | PortModelKind::NoisyLinear { step } => step,
        _ => return primary,
    };
    let Some(estimate) = step_estimate.filter(|estimate| {
        *estimate != 0 && *estimate != step && estimate.signum() == step.signum()
    }) else {
        return primary;
    };
    let alternative = generate_candidates(
        model,
        last,
        measurement_span_ms,
        gap_ms,
        Some(estimate),
        reverse_window,
    );
    let budget = primary.len();
    let mut result = Vec::with_capacity(budget);
    let mut seen = std::collections::HashSet::with_capacity(budget);
    let mut alternative = alternative.into_iter();
    for group in primary.chunks(3) {
        for candidate in group {
            if result.len() < budget && seen.insert(candidate.port) {
                result.push(*candidate);
            }
        }
        if result.len() < budget
            && let Some(mut candidate) =
                alternative.find(|candidate| !seen.contains(&candidate.port))
        {
            seen.insert(candidate.port);
            candidate.reason = PredictionReason::LearnedSuccessor {
                distance: candidate.rank,
            };
            result.push(candidate);
        }
    }
    for (rank, candidate) in result.iter_mut().enumerate() {
        candidate.rank = rank as u8;
    }
    result
}

/// Shared candidate generation for [`predict_ports_for_elapsed`] and
/// [`predict_ports_with_learning`].
fn generate_candidates(
    model: &PortModel,
    last: u16,
    measurement_span_ms: u64,
    gap_ms: u64,
    step_estimate: Option<i16>,
    reverse_window: bool,
) -> Vec<PredictionCandidate> {
    let mut candidates = Vec::with_capacity(MAX_PREDICTED_PORTS);

    match model.kind {
        PortModelKind::Stable => {
            candidates.push(PredictionCandidate {
                port: last,
                rank: 0,
                reason: PredictionReason::StablePort,
            });
        }
        PortModelKind::Periodic { ref steps } => {
            let period = steps.len();
            if period == 0 {
                return candidates;
            }
            for distance in 0..MAX_PREDICTED_PORTS {
                let mut port = last;
                for offset in 0..=distance {
                    let step = steps[(model.deltas.len() + offset) % period];
                    port = modular_add(port, step);
                }
                candidates.push(PredictionCandidate {
                    port,
                    rank: distance as u8,
                    reason: if distance == 0 {
                        PredictionReason::TopPrediction
                    } else {
                        PredictionReason::PeriodicSuccessor {
                            distance: distance as u8,
                        }
                    },
                });
            }
        }
        PortModelKind::FixedStep { step }
        | PortModelKind::Linear { step }
        | PortModelKind::NoisyLinear { step } => {
            // The learned cross-batch stride, when present and pointing the
            // SAME way as this batch, is more current than the batch's own
            // median and replaces it; a conflicting direction never overrides.
            let effective_step = match step_estimate {
                Some(estimate) if estimate != 0 && estimate.signum() == step.signum() => estimate,
                _ => step,
            };
            let base_window = match model.confidence {
                90..=100 => 6,
                75..=89 => 12,
                60..=74 => MAX_PREDICTED_PORTS,
                _ => 0,
            };
            let base_window = reverse_window_size(base_window, reverse_window);
            let extra_window = extra_window_ports(model, measurement_span_ms, gap_ms);
            let window_size = base_window
                .saturating_add(extra_window)
                .min(MAX_PREDICTED_PORTS);
            let low_confidence = model.confidence < 75;
            for distance in 0..window_size {
                let port =
                    modular_add_wide(last, i64::from(effective_step) * (distance + 1) as i64);
                candidates.push(PredictionCandidate {
                    port,
                    rank: distance as u8,
                    reason: if distance == 0 {
                        PredictionReason::TopPrediction
                    } else if low_confidence {
                        PredictionReason::LowConfidenceWindow {
                            distance: distance as u8,
                        }
                    } else {
                        PredictionReason::SuccessorWindow {
                            distance: distance as u8,
                        }
                    },
                });
            }
            // A shared CGNAT may consume ports between our observations, so the
            // peer's real next mapping can be a *shorter* stride than the batch
            // median. Emit the unit-stride successors as a bounded contention
            // hypothesis (ported P2WLAN `ContentionHypothesis`) only when the
            // batch is not already highly trusted, so a clean fixed-step
            // sequence is not diluted.
            if effective_step.unsigned_abs() > 1 && model.confidence < 95 {
                for distance in 1..=3u8 {
                    candidates.push(PredictionCandidate {
                        port: modular_add_wide(last, i64::from(distance)),
                        rank: 0,
                        reason: PredictionReason::ContentionHypothesis { step: 1, distance },
                    });
                }
            }
        }
        PortModelKind::MonotonicWindow { direction } => {
            // No justified top-1 stride; probe the bounded adjacent window in
            // the observed allocation direction.
            let step = i16::from(direction);
            let window = if is_wide_monotonic_window(&model.deltas) {
                MAX_MONOTONIC_WINDOW_PORTS
            } else {
                MAX_PREDICTED_PORTS
            };
            for distance in 1..=window {
                candidates.push(PredictionCandidate {
                    port: modular_add_wide(last, i64::from(step) * distance as i64),
                    rank: (distance - 1) as u8,
                    reason: PredictionReason::LowConfidenceWindow {
                        distance: distance as u8,
                    },
                });
            }
        }
        PortModelKind::Unpredictable { .. } => {}
    }

    // A modular wrap can push `last + step*k` to port 0 and fold two distances
    // onto the same valid port. Port 0 is not usable and a duplicate wastes
    // probe budget, so drop both and re-rank the survivors sequentially.
    let mut survivors: Vec<PredictionCandidate> = Vec::with_capacity(candidates.len());
    let mut seen_ports: std::collections::HashSet<u16> = std::collections::HashSet::new();
    for candidate in candidates {
        if candidate.port != 0 && seen_ports.insert(candidate.port) {
            survivors.push(PredictionCandidate {
                rank: survivors.len() as u8,
                ..candidate
            });
        }
    }
    candidates = survivors;

    let window_cap = if matches!(model.kind, PortModelKind::MonotonicWindow { .. })
        && is_wide_monotonic_window(&model.deltas)
    {
        MAX_MONOTONIC_WINDOW_PORTS
    } else {
        MAX_PREDICTED_PORTS
    };
    candidates.truncate(window_cap);
    candidates
}

/// Whether the model's samples are still within their trusted age.
pub fn model_is_fresh(model: &PortModel, max_age: std::time::Duration, now_ms: u64) -> bool {
    now_ms >= model.sampled_at_ms && (now_ms - model.sampled_at_ms) <= max_age.as_millis() as u64
}

/// Coarse allocation behavior inferred from several independent observations.
///
/// This is intentionally separate from [`PortModelKind`]. `PortModelKind` is
/// the predictor used when a sequence is already good enough to walk; this is
/// the admission/evidence view used to decide whether a hard NAT is
/// predictable, bounded-scatter, or high entropy. Two different ports are not
/// enough to call an allocator random.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AllocationModelKind {
    Stable,
    FixedStep { step: i16 },
    SmallWindow { direction: i8, width: u16 },
    HighEntropy,
    Unknown,
}

impl AllocationModelKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::FixedStep { .. } => "fixed_step",
            Self::SmallWindow { .. } => "small_window",
            Self::HighEntropy => "high_entropy",
            Self::Unknown => "unknown",
        }
    }

    pub fn is_predictable(self) -> bool {
        matches!(self, Self::Stable | Self::FixedStep { .. })
    }
}

/// Descriptive statistics behind an [`AllocationModelKind`] decision.
#[derive(Debug, Clone, PartialEq)]
pub struct AllocationModel {
    pub kind: AllocationModelKind,
    /// 0-100 confidence in the classification.
    pub confidence: u8,
    pub median_delta: Option<i16>,
    pub variance: Option<f32>,
    pub entropy: Option<f32>,
    pub parity_stable: Option<bool>,
    pub monotonicity: Option<f32>,
    pub repeatability: Option<f32>,
    pub public_ip_stable: Option<bool>,
    pub destination_diversity: Option<f32>,
    pub sample_count: usize,
}

/// Infer the coarse allocation behavior from independent observations.
///
/// This is the admission view used to decide whether a hard NAT is
/// predictable, bounded-scatter, or high entropy. It reuses the same
/// [`build_model`] / [`build_model_from_gapped`] machinery so the predictor and
/// the admission view never disagree about the shape.
pub fn infer_allocation_model(observations: &[MappingObservation]) -> AllocationModel {
    use std::collections::{HashMap, HashSet};

    let mut samples = observations
        .iter()
        .filter(|observation| {
            observation.responded_at_ms > 0 && observation.responded_at_ms >= observation.sent_at_ms
        })
        .collect::<Vec<_>>();
    samples.sort_by_key(|observation| observation.sequence);
    let sample_count = samples.len();
    let public_ip_stable = samples.first().map(|first| {
        samples
            .iter()
            .all(|sample| sample.observed_ip == first.observed_ip)
    });
    let destination_diversity = (sample_count > 0).then(|| {
        samples
            .iter()
            .map(|sample| sample.observed_port)
            .collect::<HashSet<_>>()
            .len() as f32
            / sample_count as f32
    });
    let unknown = |kind| AllocationModel {
        kind,
        confidence: 0,
        median_delta: None,
        variance: None,
        entropy: None,
        parity_stable: None,
        monotonicity: None,
        repeatability: None,
        public_ip_stable,
        destination_diversity,
        sample_count,
    };
    if sample_count < 3
        || samples
            .windows(2)
            .any(|window| window[1].sequence <= window[0].sequence)
        || samples
            .windows(2)
            .any(|window| window[1].sent_at_ms < window[0].sent_at_ms)
        || public_ip_stable != Some(true)
    {
        return unknown(AllocationModelKind::Unknown);
    }

    if samples
        .windows(2)
        .any(|pair| pair[1].sequence - pair[0].sequence > 1)
    {
        let batch = MappingBatch {
            observations: samples.iter().map(|sample| (*sample).clone()).collect(),
            started_at_ms: samples[0].sent_at_ms,
        };
        let model = build_model_from_gapped(&batch, batch.public_ip(), batch.ordered_ports());
        let kind = match model.kind {
            PortModelKind::Stable => AllocationModelKind::Stable,
            PortModelKind::FixedStep { step } => AllocationModelKind::FixedStep { step },
            _ => AllocationModelKind::Unknown,
        };
        return AllocationModel {
            confidence: model.confidence.min(60),
            ..unknown(kind)
        };
    }

    let ports = samples
        .iter()
        .map(|sample| sample.observed_port)
        .collect::<Vec<_>>();
    let deltas = ports
        .windows(2)
        .map(|window| modular_difference(window[0], window[1]))
        .collect::<Vec<_>>();
    let non_zero = deltas.iter().filter(|delta| **delta != 0).count();
    let positive = deltas.iter().filter(|delta| **delta > 0).count();
    let negative = deltas.iter().filter(|delta| **delta < 0).count();
    let monotonicity = (positive.max(negative) as f32) / deltas.len() as f32;
    let median_delta = (!deltas.is_empty()).then(|| median(&deltas));
    let mean =
        deltas.iter().map(|delta| f32::from(*delta)).sum::<f32>() / deltas.len().max(1) as f32;
    let variance = (!deltas.is_empty()).then(|| {
        deltas
            .iter()
            .map(|delta| {
                let distance = f32::from(*delta) - mean;
                distance * distance
            })
            .sum::<f32>()
            / deltas.len() as f32
    });
    let mut delta_frequencies = HashMap::<i16, usize>::new();
    for delta in &deltas {
        *delta_frequencies.entry(*delta).or_default() += 1;
    }
    let entropy = if delta_frequencies.len() <= 1 {
        Some(0.0)
    } else {
        let denominator = (delta_frequencies.len() as f32).ln();
        Some(
            delta_frequencies
                .values()
                .map(|count| {
                    let probability = *count as f32 / deltas.len() as f32;
                    -probability * probability.ln()
                })
                .sum::<f32>()
                / denominator,
        )
    };
    let parity_stable = (non_zero > 0).then(|| {
        let parity = deltas[0].unsigned_abs() % 2;
        deltas
            .iter()
            .filter(|delta| **delta != 0)
            .all(|delta| delta.unsigned_abs() % 2 == parity)
    });
    let repeatability = Some(
        deltas
            .iter()
            .filter(|delta| deltas.iter().filter(|other| *other == *delta).count() > 1)
            .count() as f32
            / deltas.len().max(1) as f32,
    );

    if deltas.iter().all(|delta| *delta == 0) {
        return AllocationModel {
            kind: AllocationModelKind::Stable,
            confidence: 98,
            median_delta,
            variance,
            entropy,
            parity_stable,
            monotonicity: Some(1.0),
            repeatability,
            public_ip_stable,
            destination_diversity,
            sample_count,
        };
    }

    if deltas.iter().all(|delta| *delta == deltas[0]) && deltas[0] != 0 {
        return AllocationModel {
            kind: AllocationModelKind::FixedStep { step: deltas[0] },
            confidence: 96,
            median_delta,
            variance,
            entropy,
            parity_stable,
            monotonicity: Some(monotonicity),
            repeatability,
            public_ip_stable,
            destination_diversity,
            sample_count,
        };
    }

    let same_direction = positive == deltas.len() || negative == deltas.len();
    let min_delta = deltas.iter().copied().min().unwrap_or_default();
    let max_delta = deltas.iter().copied().max().unwrap_or_default();
    let width = (i32::from(max_delta) - i32::from(min_delta)) as u16;
    if same_direction && width <= 8 {
        return AllocationModel {
            kind: AllocationModelKind::SmallWindow {
                direction: if positive == deltas.len() { 1 } else { -1 },
                width,
            },
            confidence: 78u8.saturating_sub(width.min(8) as u8 * 4),
            median_delta,
            variance,
            entropy,
            parity_stable,
            monotonicity: Some(monotonicity),
            repeatability,
            public_ip_stable,
            destination_diversity,
            sample_count,
        };
    }

    let distinct_ports = ports.iter().copied().collect::<HashSet<_>>().len();
    if distinct_ports >= sample_count.saturating_sub(1)
        && (monotonicity < 0.75
            || variance.is_some_and(|value| value > 64.0)
            || entropy.is_some_and(|value| value >= 0.75))
    {
        return AllocationModel {
            kind: AllocationModelKind::HighEntropy,
            confidence: 72,
            median_delta,
            variance,
            entropy,
            parity_stable,
            monotonicity: Some(monotonicity),
            repeatability,
            public_ip_stable,
            destination_diversity,
            sample_count,
        };
    }

    AllocationModel {
        kind: AllocationModelKind::Unknown,
        confidence: 20,
        median_delta,
        variance,
        entropy,
        parity_stable,
        monotonicity: Some(monotonicity),
        repeatability,
        public_ip_stable,
        destination_diversity,
        sample_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn ip() -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(220, 163, 6, 190))
    }

    fn observation_at(sequence: u16, observed: u16, responded_at_ms: u64) -> MappingObservation {
        MappingObservation {
            sequence,
            observed_port: observed,
            observed_ip: ip(),
            sent_at_ms: 1000,
            responded_at_ms,
        }
    }

    fn batch_from(sequence: &[u16]) -> MappingBatch {
        MappingBatch {
            observations: sequence
                .iter()
                .enumerate()
                .map(|(index, port)| observation_at(index as u16, *port, 1050))
                .collect(),
            started_at_ms: 1000,
        }
    }

    #[test]
    fn modular_helpers_wrap() {
        assert_eq!(modular_difference(65535, 1), 2);
        assert_eq!(modular_difference(1, 65535), -2);
        assert_eq!(modular_add(65535, 2), 1);
        assert_eq!(modular_add(1, -2), 65535);
        assert_eq!(modular_add_wide(1, 2 * 65536), 1);
    }

    #[test]
    fn fixed_step_model_and_prediction() {
        let model = build_model(&[100, 102, 104, 106], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::FixedStep { step: 2 });
        assert_eq!(model.confidence, 95);
        let candidates = predict_ports(&model, 106);
        assert_eq!(candidates[0].port, 108);
        assert_eq!(candidates[0].reason, PredictionReason::TopPrediction);
        assert_eq!(candidates.len(), 6);
    }

    #[test]
    fn stable_model_predicts_same_port() {
        let model = build_model(&[30000, 30000, 30000], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::Stable);
        let candidates = predict_ports(&model, 30000);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].port, 30000);
        assert_eq!(candidates[0].reason, PredictionReason::StablePort);
    }

    #[test]
    fn noisy_linear_walks_dominant_step() {
        // 1,1,4: dominant step +1 (majority), other delta a multiple, spread > 2.
        let model = build_model(&[100, 101, 102, 106], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::NoisyLinear { step: 1 });
        let candidates = predict_ports(&model, 106);
        assert_eq!(candidates[0].port, 107);
    }

    #[test]
    fn periodic_model_repeats_steps() {
        let model = build_model(&[100, 101, 100, 101, 100, 101], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::Periodic { steps: vec![1, -1] });
        let candidates = predict_ports(&model, 100);
        // deltas.len() = 5, next step index (5+0)%2 = 1 => -1 => 99
        assert_eq!(candidates[0].port, 99);
    }

    #[test]
    fn mixed_direction_is_unpredictable() {
        let model = build_model(&[100, 102, 100, 104], Some(ip()), 0);
        assert!(matches!(model.kind, PortModelKind::Unpredictable { .. }));
    }

    #[test]
    fn monotonic_window_emits_bounded_window() {
        // all forward, spread > 2 so not Linear.
        let model = build_model(&[100, 114, 128, 133], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::MonotonicWindow { direction: 1 });
        let candidates = predict_ports(&model, 133);
        assert_eq!(candidates[0].port, 134);
        assert_eq!(candidates.len(), MAX_PREDICTED_PORTS);
    }

    #[test]
    fn wide_monotonic_window_uses_wide_cap() {
        // one burst beyond MAX_PREDICTED_PORTS keeps same direction.
        let model = build_model(&[100, 114, 128, 160], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::MonotonicWindow { direction: 1 });
        let candidates = predict_ports(&model, 160);
        assert_eq!(candidates.len(), MAX_MONOTONIC_WINDOW_PORTS);
    }

    #[test]
    fn gapped_batch_downgrades_to_monotonic_window() {
        // successful sequences 0,1,3 skip 2: gap; run [100,101] too short.
        let batch = MappingBatch {
            observations: vec![
                observation_at(0, 100, 1050),
                observation_at(1, 101, 1050),
                observation_at(2, 0, 0), // timed out
                observation_at(3, 102, 1050),
            ],
            started_at_ms: 1000,
        };
        let model = build_model_for_batch(&batch, std::time::Duration::from_secs(5), 1100).unwrap();
        assert!(matches!(model.kind, PortModelKind::MonotonicWindow { .. }));
    }

    #[test]
    fn inconsistent_batch_rejected() {
        let mut batch = batch_from(&[100, 101, 102]);
        batch.observations[2].observed_ip = IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4));
        assert_eq!(
            build_model_for_batch(&batch, std::time::Duration::from_secs(5), 1100),
            Err(ModelRejection::InconsistentBatch)
        );
    }

    #[test]
    fn stale_batch_rejected() {
        let batch = batch_from(&[100, 101, 102]);
        assert_eq!(
            build_model_for_batch(&batch, std::time::Duration::from_millis(10), 1_000_000),
            Err(ModelRejection::BatchStale)
        );
    }

    #[test]
    fn insufficient_samples_unpredictable() {
        let model = build_model(&[100, 102], Some(ip()), 0);
        assert_eq!(
            model.kind,
            PortModelKind::Unpredictable {
                reason: ModelRejection::InsufficientSamples
            }
        );
    }

    // --- Golden vectors mirroring P2WLAN `client/nat/tests/prediction_correctness.rs`
    // and `mapping.rs` unit tests. These pin the ported classifier's behavior so
    // a future refactor cannot silently drift from the upstream model.

    #[test]
    fn golden_plain_fixed_step_is_top1_successor() {
        // P2WLAN: a regular +1 allocator predicts last+1 first.
        let model = build_model(&[30000, 30001, 30002, 30003], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::FixedStep { step: 1 });
        assert_eq!(predict_ports(&model, 30003)[0].port, 30004);
    }

    #[test]
    fn golden_negative_fixed_step_walks_down() {
        let model = build_model(&[30003, 30002, 30001, 30000], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::FixedStep { step: -1 });
        assert_eq!(predict_ports(&model, 30000)[0].port, 29999);
    }

    #[test]
    fn golden_step_two_predicts_by_two() {
        // P2WLAN `adaptive.rs` golden: stride 2 keeps its magnitude.
        let model = build_model(&[50000, 50002, 50004, 50006], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::FixedStep { step: 2 });
        assert_eq!(predict_ports(&model, 50006)[0].port, 50008);
    }

    #[test]
    fn golden_monotonic_cgnat_emits_direction_window() {
        // P2WLAN Mini-Air trace: +14,+14,+5 (no reusable stride, forward only).
        let model = build_model(&[30000, 30014, 30028, 30033], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::MonotonicWindow { direction: 1 });
        let candidates = predict_ports(&model, 30033);
        assert_eq!(candidates[0].port, 30034);
    }

    #[test]
    fn golden_noisy_linear_over_shared_cgnat() {
        // P2WLAN: `1,1,4` — dominant +1 with a same-direction jump.
        let model = build_model(&[40000, 40001, 40002, 40006], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::NoisyLinear { step: 1 });
    }

    #[test]
    fn golden_periodic_alternation() {
        // P2WLAN: `+1,-1,+1,-1` is periodic, not unpredictable.
        let model = build_model(&[100, 101, 100, 101, 100, 101, 100], Some(ip()), 0);
        assert_eq!(model.kind, PortModelKind::Periodic { steps: vec![1, -1] });
    }

    #[test]
    fn golden_wraps_around_port_zero() {
        // A +1 allocator wrapping 65535 -> 1 yields a +2 raw delta between the
        // last two samples; the predictor must move forward from `last` and
        // never emit port 0.
        let model = build_model(&[65533, 65534, 65535, 1], Some(ip()), 0);
        let candidates = predict_ports(&model, 1);
        assert!(candidates.iter().all(|c| c.port != 0));
        assert!(!candidates.is_empty());
    }

    #[test]
    fn golden_gapped_batch_uses_longest_clean_run() {
        // Sequences 0,1,2,4 (3 timed out): the clean run [200,201,202] wins.
        let batch = MappingBatch {
            observations: vec![
                observation_at(0, 200, 1050),
                observation_at(1, 201, 1050),
                observation_at(2, 202, 1050),
                observation_at(3, 0, 0),
                observation_at(4, 204, 1050),
            ],
            started_at_ms: 1000,
        };
        let model = build_model_for_batch(&batch, std::time::Duration::from_secs(5), 1100).unwrap();
        assert_eq!(model.kind, PortModelKind::FixedStep { step: 1 });
    }

    #[test]
    fn learning_predictor_keeps_fresh_hypothesis_then_adds_estimate() {
        let model = build_model(&[100, 102, 104, 106], Some(ip()), 0);
        // No estimate: identical to the plain predictor.
        let plain = predict_ports(&model, 106);
        let learned = predict_ports_with_learning(&model, 106, 0, 0, None, false);
        assert_eq!(plain, learned);

        // A same-direction estimate contributes bounded secondary slots but the
        // fresh top prediction stays first. (Estimate 1 differs from the batch
        // step 2, so its odd-offset ports are not already in the window.)
        let learned = predict_ports_with_learning(&model, 106, 0, 0, Some(1), false);
        assert_eq!(learned[0].port, plain[0].port);
        assert!(
            learned
                .iter()
                .any(|c| matches!(c.reason, PredictionReason::LearnedSuccessor { .. }))
        );
    }

    #[test]
    fn elapsed_window_grows_with_cgnat_consumption() {
        // +1/+3/+1 (step +1, some overshoot) with a 1000ms measurement span and
        // a 1000ms gap should add extra successor ports.
        let model = build_model(&[100, 101, 104, 105, 106], Some(ip()), 0);
        let base = predict_ports_for_elapsed(&model, 106, 0, 0);
        let elapsed = predict_ports_for_elapsed(&model, 106, 1000, 1000);
        assert!(elapsed.len() >= base.len());
        // A zero gap never adds ports.
        assert_eq!(predict_ports_for_elapsed(&model, 106, 1000, 0), base);
    }

    #[test]
    fn admission_stable_ports_are_not_called_random() {
        let observations: Vec<MappingObservation> = [30000u16, 30000, 30000]
            .into_iter()
            .enumerate()
            .map(|(i, port)| observation_at(i as u16, port, 1050))
            .collect();
        let model = infer_allocation_model(&observations);
        assert_eq!(model.kind, AllocationModelKind::Stable);
        assert!(model.kind.is_predictable());
        assert_eq!(model.confidence, 98);
    }

    #[test]
    fn admission_fixed_step_and_high_entropy() {
        let fixed: Vec<MappingObservation> = [100u16, 102, 104, 106]
            .into_iter()
            .enumerate()
            .map(|(i, port)| observation_at(i as u16, port, 1050))
            .collect();
        assert_eq!(
            infer_allocation_model(&fixed).kind,
            AllocationModelKind::FixedStep { step: 2 }
        );

        let random: Vec<MappingObservation> = [100u16, 900, 200, 5000, 70]
            .into_iter()
            .enumerate()
            .map(|(i, port)| observation_at(i as u16, port, 1050))
            .collect();
        assert_eq!(
            infer_allocation_model(&random).kind,
            AllocationModelKind::HighEntropy
        );
    }
}
