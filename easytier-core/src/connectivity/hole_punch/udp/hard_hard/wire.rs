//! Hard↔Hard coordination envelope carried through signaling.
//!
//! Ported from P2WLAN's `hard_hard/coordination.rs` + `hard_hard/wire_v2.rs`.
//!
//! The envelope is a compact, opaque token the signaling service forwards
//! verbatim. Two encodings are recognised:
//!
//! - the classic `hh1:<role>:<token>:<generations>...` text form, and
//! - the fixed 90-byte base64 `hh2:` form that also carries the offer/answer
//!   parameters, phase, strategy order and transcript digest.
//!
//! Unknown `hh<digits>:` versions are reserved and must be rejected rather than
//! treated as ordinary offers, so a future protocol cannot be silently
//! misinterpreted.

use base64::Engine as _;
use sha2::Digest as _;
use std::net::SocketAddr;

/// Size of the fixed hh2 envelope.
const HARD_HARD_V2_BYTES: usize = 90;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardHardRole {
    Initiator,
    Responder,
}

/// The six coordination stages of the rendezvous barrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HardHardV2Stage {
    Offer = 0,
    Answer = 1,
    Ready = 2,
    ReadyAck = 3,
    Sync = 4,
    SyncAck = 5,
}

impl HardHardV2Stage {
    /// Whether this stage is part of the readiness barrier (not send/content).
    pub fn is_barrier(self) -> bool {
        matches!(
            self,
            Self::Ready | Self::ReadyAck | Self::Sync | Self::SyncAck
        )
    }
}

/// Measured alternatives advertised by one endpoint. Prediction candidates
/// occupy a bounded prefix; the optional anchor must occur in the full set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HardHardOfferParameters {
    pub socket_count: u8,
    pub prediction_count: u8,
    pub anchor_port: u16,
}

impl HardHardOfferParameters {
    /// Whether these parameters are consistent with the advertised candidates.
    pub fn is_valid(self, candidates: &[SocketAddr]) -> bool {
        use std::collections::HashSet;
        matches!(self.socket_count, 2 | 4 | 8)
            && self.prediction_count <= 32
            && usize::from(self.prediction_count) <= candidates.len()
            && !candidates.is_empty()
            && candidates.iter().copied().collect::<HashSet<_>>().len() == candidates.len()
            && candidates
                .iter()
                .all(|endpoint| endpoint.port() != 0 && endpoint.ip() == candidates[0].ip())
            && (self.anchor_port == 0 || candidates.iter().any(|p| p.port() == self.anchor_port))
    }
}

/// The three probe strategies both sides can agree on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum HardHardProbeStrategy {
    Predictable = 1,
    FixedAnchor = 2,
    Birthday = 3,
}

impl HardHardProbeStrategy {
    /// Select a strategy given both offers and a deterministic ordering.
    pub fn select_with_order(
        a: HardHardOfferParameters,
        b: HardHardOfferParameters,
        order: u8,
    ) -> Self {
        let choices = match order {
            1 => [Self::Predictable, Self::FixedAnchor, Self::Birthday],
            2 => [Self::Birthday, Self::Predictable, Self::FixedAnchor],
            _ => [Self::FixedAnchor, Self::Predictable, Self::Birthday],
        };
        choices
            .into_iter()
            .find(|strategy| match strategy {
                Self::FixedAnchor => a.anchor_port != 0 && b.anchor_port != 0,
                Self::Predictable => a.prediction_count != 0 && b.prediction_count != 0,
                Self::Birthday => true,
            })
            .unwrap_or(Self::Birthday)
    }

    pub fn from_wire(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Predictable),
            2 => Some(Self::FixedAnchor),
            3 => Some(Self::Birthday),
            _ => None,
        }
    }
}

/// The agreed strategy bound to a transcript checksum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardHardAgreedPlan {
    pub strategy: HardHardProbeStrategy,
    pub digest: [u8; 16],
}

/// The offer/answer parameters carried inside an hh2 envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardHardV2Envelope {
    pub stage: HardHardV2Stage,
    pub local: HardHardOfferParameters,
    pub remote: HardHardOfferParameters,
    pub phase: bool,
    pub strategy_order: u8,
    pub agreement: Option<HardHardAgreedPlan>,
    pub rtt_ms: u16,
    pub uncertainty_ms: u16,
}

const HARD_HARD_MODEL_NAMES: [&str; 10] = [
    "unknown",
    "stable",
    "fixed_step",
    "small_window",
    "high_entropy",
    "linear",
    "noisy_linear",
    "monotonic_window",
    "periodic",
    "unpredictable",
];

/// Compact coordination metadata exchanged through signaling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardHardCoordination {
    pub v2: Option<HardHardV2Envelope>,
    pub role: HardHardRole,
    /// Hex token; only `token.len() == 16` bytes are encodable in hh2.
    pub token: String,
    pub local_network_generation: u64,
    pub remote_candidate_epoch: u64,
    pub local_profile_generation: u64,
    pub remote_profile_generation: u64,
    pub local_prediction_confidence: u8,
    pub remote_prediction_confidence: u8,
    pub local_prediction_model: String,
    pub remote_prediction_model: String,
    pub remote_network_generation: u64,
}

impl HardHardCoordination {
    /// Whether a value belongs to the reserved Hard↔Hard version namespace.
    pub fn looks_like(value: &str) -> bool {
        value.split_once(':').is_some_and(|(prefix, _)| {
            prefix.strip_prefix("hh").is_some_and(|version| {
                !version.is_empty() && version.bytes().all(|c| c.is_ascii_digit())
            })
        })
    }

    /// Parse either the hh1 text form or the hh2 binary form.
    pub fn parse(value: &str) -> Option<Self> {
        if value.starts_with("hh2:") {
            return Self::parse_v2(value);
        }
        Self::parse_v1(value)
    }

    fn parse_v1(value: &str) -> Option<Self> {
        const PREFIX: &str = "hh1";
        let mut fields = value.split(':');
        if fields.next()? != PREFIX {
            return None;
        }
        let role = match fields.next()? {
            "i" => HardHardRole::Initiator,
            "r" => HardHardRole::Responder,
            _ => return None,
        };
        let token = fields.next()?.to_string();
        if token.is_empty()
            || token.len() > 32
            || !token
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        {
            return None;
        }
        let local_network_generation = fields.next()?.parse().ok()?;
        let remote_candidate_epoch = fields.next()?.parse().ok()?;
        let local_profile_generation = fields.next()?.parse().ok()?;
        let remote_profile_generation = fields.next()?.parse().ok()?;
        let local_prediction_confidence = fields.next().unwrap_or("0").parse().ok()?;
        let remote_prediction_confidence = fields.next().unwrap_or("0").parse().ok()?;
        let remote_network_generation = fields.next().unwrap_or("0").parse().ok()?;
        let local_prediction_model = fields.next().unwrap_or("unknown").to_string();
        let remote_prediction_model = fields.next().unwrap_or("unknown").to_string();
        for model in [&local_prediction_model, &remote_prediction_model] {
            if model.len() > 32
                || !model
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            {
                return None;
            }
        }
        if fields.next().is_some() {
            return None;
        }
        Some(Self {
            v2: None,
            role,
            token,
            local_network_generation,
            remote_candidate_epoch,
            local_profile_generation,
            remote_profile_generation,
            local_prediction_confidence,
            remote_prediction_confidence,
            remote_network_generation,
            local_prediction_model,
            remote_prediction_model,
        })
    }

    /// Encode the envelope. `None` (malformed internal input) is reserved as
    /// `hh2:invalid` so a bad sender can never masquerade as an ordinary offer.
    pub fn encode(&self) -> String {
        if let Some(meta) = &self.v2 {
            return self
                .encode_v2(meta)
                .unwrap_or_else(|| "hh2:invalid".to_string());
        }
        format!(
            "hh1:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            match self.role {
                HardHardRole::Initiator => "i",
                HardHardRole::Responder => "r",
            },
            self.token,
            self.local_network_generation,
            self.remote_candidate_epoch,
            self.local_profile_generation,
            self.remote_profile_generation,
            self.local_prediction_confidence,
            self.remote_prediction_confidence,
            self.remote_network_generation,
            self.local_prediction_model,
            self.remote_prediction_model,
        )
    }

    fn encode_v2(&self, meta: &HardHardV2Envelope) -> Option<String> {
        let token = decode_hex_16(&self.token)?;
        if meta.strategy_order > 2 {
            return None;
        }
        let mut bytes = Vec::with_capacity(HARD_HARD_V2_BYTES);
        bytes.push(
            (meta.stage as u8 & 3)
                | ((meta.stage as u8 & 4) << 4)
                | u8::from(self.role == HardHardRole::Responder) << 2
                | u8::from(meta.phase) << 3
                | meta.strategy_order << 4,
        );
        bytes.extend_from_slice(&token);
        for value in [
            self.local_network_generation,
            self.remote_candidate_epoch,
            self.local_profile_generation,
            self.remote_profile_generation,
            self.remote_network_generation,
        ] {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        bytes.extend_from_slice(&[
            self.local_prediction_confidence,
            self.remote_prediction_confidence,
        ]);
        for name in [&self.local_prediction_model, &self.remote_prediction_model] {
            bytes.push(
                HARD_HARD_MODEL_NAMES
                    .iter()
                    .position(|known| *known == name)? as u8,
            );
        }
        for offer in [meta.local, meta.remote] {
            bytes.extend_from_slice(&[offer.socket_count, offer.prediction_count]);
            bytes.extend_from_slice(&offer.anchor_port.to_be_bytes());
        }
        bytes.push(meta.agreement.map_or(0, |plan| plan.strategy as u8));
        bytes.extend_from_slice(&meta.agreement.map_or([0; 16], |plan| plan.digest));
        bytes.extend_from_slice(&meta.rtt_ms.to_be_bytes());
        bytes.extend_from_slice(&meta.uncertainty_ms.to_be_bytes());
        if bytes.len() != HARD_HARD_V2_BYTES {
            return None;
        }
        Some(format!(
            "hh2:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
        ))
    }

    fn parse_v2(value: &str) -> Option<Self> {
        let payload = value.strip_prefix("hh2:")?;
        if value.len() > 128 {
            return None;
        }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .ok()?;
        if bytes.len() != HARD_HARD_V2_BYTES || bytes[0] & 128 != 0 || ((bytes[0] >> 4) & 3) > 2 {
            return None;
        }
        let flags = bytes[0];
        let stage = match (flags & 3) | ((flags >> 4) & 4) {
            0 => HardHardV2Stage::Offer,
            1 => HardHardV2Stage::Answer,
            2 => HardHardV2Stage::Ready,
            3 => HardHardV2Stage::ReadyAck,
            4 => HardHardV2Stage::Sync,
            5 => HardHardV2Stage::SyncAck,
            _ => return None,
        };
        let role = if flags & 4 != 0 {
            HardHardRole::Responder
        } else {
            HardHardRole::Initiator
        };
        if (matches!(
            stage,
            HardHardV2Stage::Answer | HardHardV2Stage::ReadyAck | HardHardV2Stage::SyncAck
        )) != (role == HardHardRole::Responder)
        {
            return None;
        }
        let mut cursor = 17;
        let mut number = || {
            let result = u64::from_be_bytes(bytes[cursor..cursor + 8].try_into().ok()?);
            cursor += 8;
            Some(result)
        };
        let local_network_generation = number()?;
        let remote_candidate_epoch = number()?;
        let local_profile_generation = number()?;
        let remote_profile_generation = number()?;
        let remote_network_generation = number()?;
        let local_prediction_confidence = bytes[57];
        let remote_prediction_confidence = bytes[58];
        if local_prediction_confidence > 100 || remote_prediction_confidence > 100 {
            return None;
        }
        let local_prediction_model = HARD_HARD_MODEL_NAMES
            .get(usize::from(bytes[59]))?
            .to_string();
        let remote_prediction_model = HARD_HARD_MODEL_NAMES
            .get(usize::from(bytes[60]))?
            .to_string();
        let offer = |offset: usize| -> Option<HardHardOfferParameters> {
            let socket_count = bytes[offset];
            let prediction_count = bytes[offset + 1];
            if !matches!(socket_count, 0 | 2 | 4 | 8) || prediction_count > 32 {
                return None;
            }
            Some(HardHardOfferParameters {
                socket_count,
                prediction_count,
                anchor_port: u16::from_be_bytes(bytes[offset + 2..offset + 4].try_into().ok()?),
            })
        };
        let local = offer(61)?;
        let remote = offer(65)?;
        if local.socket_count == 0 || (stage != HardHardV2Stage::Offer && remote.socket_count == 0)
        {
            return None;
        }
        let digest: [u8; 16] = bytes[70..86].try_into().ok()?;
        let agreement = if stage == HardHardV2Stage::Offer {
            if bytes[69] != 0 || digest != [0; 16] || remote != HardHardOfferParameters::default() {
                return None;
            }
            None
        } else {
            Some(HardHardAgreedPlan {
                strategy: HardHardProbeStrategy::from_wire(bytes[69])?,
                digest,
            })
        };
        Some(Self {
            role,
            token: encode_hex(&bytes[1..17]),
            local_network_generation,
            remote_candidate_epoch,
            local_profile_generation,
            remote_profile_generation,
            local_prediction_confidence,
            remote_prediction_confidence,
            local_prediction_model,
            remote_prediction_model,
            remote_network_generation,
            v2: Some(HardHardV2Envelope {
                stage,
                local,
                remote,
                phase: flags & 8 != 0,
                agreement,
                strategy_order: (flags >> 4) & 3,
                rtt_ms: u16::from_be_bytes(bytes[86..88].try_into().ok()?),
                uncertainty_ms: u16::from_be_bytes(bytes[88..90].try_into().ok()?),
            }),
        })
    }

    /// Build the responder's answer from the initiator's offer.
    pub fn as_answer(&self, local_prediction_confidence: u8, local_model: String) -> Self {
        Self {
            v2: self.v2.as_ref().map(|offer| HardHardV2Envelope {
                stage: HardHardV2Stage::Answer,
                local: HardHardOfferParameters::default(),
                remote: offer.local,
                phase: offer.phase,
                strategy_order: offer.strategy_order,
                agreement: None,
                rtt_ms: 0,
                uncertainty_ms: 0,
            }),
            role: HardHardRole::Responder,
            token: self.token.clone(),
            local_network_generation: 0,
            remote_candidate_epoch: 0,
            local_profile_generation: 0,
            remote_profile_generation: self.local_profile_generation,
            local_prediction_confidence,
            remote_prediction_confidence: self.local_prediction_confidence,
            remote_network_generation: self.local_network_generation,
            local_prediction_model: local_model,
            remote_prediction_model: self.local_prediction_model.clone(),
        }
    }
}

/// Canonical transcript digest binding both full candidate sets, directional
/// generations, registrations, phase and the server-clock rendezvous time. It
/// is an agreement checksum, not an authentication primitive.
#[allow(clippy::too_many_arguments)]
pub fn plan_digest(
    offer: &HardHardCoordination,
    answer: &HardHardCoordination,
    offered: &[SocketAddr],
    answered: &[SocketAddr],
    registrations: (u64, u64),
    server_deadline: u64,
    strategy: HardHardProbeStrategy,
) -> Option<[u8; 16]> {
    let offer_meta = offer.v2.as_ref()?;
    let answer_meta = answer.v2.as_ref()?;
    if offer_meta.stage != HardHardV2Stage::Offer
        || answer_meta.stage != HardHardV2Stage::Answer
        || offer.role != HardHardRole::Initiator
        || answer.role != HardHardRole::Responder
        || strategy
            != HardHardProbeStrategy::select_with_order(
                offer_meta.local,
                answer_meta.local,
                offer_meta.strategy_order,
            )
        || offer_meta.strategy_order != answer_meta.strategy_order
        || offer.token != answer.token
        || offer_meta.phase != answer_meta.phase
        || answer_meta.remote != offer_meta.local
        || !offer_meta.local.is_valid(offered)
        || !answer_meta.local.is_valid(answered)
        || registrations.0 == 0
        || registrations.1 == 0
        || server_deadline == 0
    {
        return None;
    }
    let mut hash = sha2::Sha256::new();
    hash.update(b"p2wlan/hh2/plan/v1\0");
    hash.update(registrations.0.to_be_bytes());
    hash.update(registrations.1.to_be_bytes());
    hash.update(server_deadline.to_be_bytes());
    hash.update([strategy as u8]);
    for (envelope, candidates) in [(offer, offered), (answer, answered)] {
        let mut normalized = envelope.clone();
        normalized.v2.as_mut()?.agreement = None;
        let encoded = normalized.encode_v2(normalized.v2.as_ref()?)?;
        hash.update((encoded.len() as u16).to_be_bytes());
        hash.update(encoded.as_bytes());
        hash.update((candidates.len() as u16).to_be_bytes());
        for endpoint in candidates {
            let value = endpoint.to_string();
            hash.update((value.len() as u16).to_be_bytes());
            hash.update(value.as_bytes());
        }
    }
    let digest = hash.finalize();
    digest[..16].try_into().ok()
}

/// Bind an already agreed transcript to an earlier start. It cannot alter
/// candidates, strategy or phase (P2WLAN `hard_hard_start_agreement`).
pub fn start_agreement(base: HardHardAgreedPlan, server_time_ms: u64) -> HardHardAgreedPlan {
    let mut hash = sha2::Sha256::new();
    hash.update(b"p2wlan/hh2/start/v1\0");
    hash.update(base.digest);
    hash.update([base.strategy as u8]);
    hash.update(server_time_ms.to_be_bytes());
    let hash = hash.finalize();
    let mut digest = [0; 16];
    digest.copy_from_slice(&hash[..16]);
    HardHardAgreedPlan {
        strategy: base.strategy,
        digest,
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xf) as usize] as char);
    }
    out
}

fn decode_hex_16(value: &str) -> Option<[u8; 16]> {
    if value.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    let bytes = value.as_bytes();
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = (bytes[i * 2] as char).to_digit(16)?;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)?;
        *slot = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token() -> String {
        // 16 bytes => 32 hex chars, matching the hh2 fixed-width token.
        "0123456789abcdef0123456789abcdef".to_string()
    }

    fn offer_coord() -> HardHardCoordination {
        HardHardCoordination {
            v2: Some(HardHardV2Envelope {
                stage: HardHardV2Stage::Offer,
                local: HardHardOfferParameters {
                    socket_count: 4,
                    prediction_count: 8,
                    anchor_port: 40000,
                },
                remote: HardHardOfferParameters::default(),
                phase: true,
                strategy_order: 0,
                agreement: None,
                rtt_ms: 0,
                uncertainty_ms: 0,
            }),
            role: HardHardRole::Initiator,
            token: token(),
            local_network_generation: 7,
            remote_candidate_epoch: 0,
            local_profile_generation: 3,
            remote_profile_generation: 0,
            local_prediction_confidence: 80,
            remote_prediction_confidence: 0,
            local_prediction_model: "fixed_step".to_string(),
            remote_prediction_model: "unknown".to_string(),
            remote_network_generation: 0,
        }
    }

    #[test]
    fn looks_like_reserves_version_namespace() {
        assert!(HardHardCoordination::looks_like("hh1:i:abc"));
        assert!(HardHardCoordination::looks_like("hh2:AAAA"));
        assert!(HardHardCoordination::looks_like("hh42:x"));
        assert!(!HardHardCoordination::looks_like("hhx:abc"));
        assert!(!HardHardCoordination::looks_like("plain-candidate"));
        assert!(!HardHardCoordination::looks_like("hh:abc"));
    }

    #[test]
    fn v1_round_trips() {
        let coord = HardHardCoordination {
            v2: None,
            ..offer_coord()
        };
        let encoded = coord.encode();
        assert!(encoded.starts_with("hh1:i:"));
        assert_eq!(HardHardCoordination::parse(&encoded), Some(coord));
    }

    #[test]
    fn v2_round_trips() {
        let coord = offer_coord();
        let encoded = coord.encode();
        assert!(encoded.starts_with("hh2:"));
        assert_eq!(HardHardCoordination::parse(&encoded), Some(coord));
    }

    #[test]
    fn v2_answer_round_trips_with_agreement() {
        let mut answer = offer_coord().as_answer(70, "linear".to_string());
        // The responder fills its own (local) offer before sending.
        answer.v2.as_mut().unwrap().local = HardHardOfferParameters {
            socket_count: 4,
            prediction_count: 6,
            anchor_port: 41000,
        };
        answer.v2.as_mut().unwrap().agreement = Some(HardHardAgreedPlan {
            strategy: HardHardProbeStrategy::Birthday,
            digest: [0xab; 16],
        });
        let encoded = answer.encode();
        let parsed = HardHardCoordination::parse(&encoded).unwrap();
        assert_eq!(parsed, answer);
        assert_eq!(parsed.v2.unwrap().stage, HardHardV2Stage::Answer);
    }

    #[test]
    fn v2_rejects_stage_role_mismatch() {
        // An Answer must be a responder. Text encode does not self-validate, but
        // parse must reject the inconsistent stage/role pair.
        let mut coord = offer_coord();
        let meta = coord.v2.as_mut().unwrap();
        meta.stage = HardHardV2Stage::Answer;
        // role is still Initiator.
        let encoded = coord.encode();
        assert!(HardHardCoordination::parse(&encoded).is_none());
    }

    #[test]
    fn select_with_order_prefers_anchor_then_prediction() {
        let with_anchor = HardHardOfferParameters {
            socket_count: 4,
            prediction_count: 8,
            anchor_port: 40000,
        };
        let prediction_only = HardHardOfferParameters {
            socket_count: 4,
            prediction_count: 8,
            anchor_port: 0,
        };
        assert_eq!(
            HardHardProbeStrategy::select_with_order(with_anchor, with_anchor, 0),
            HardHardProbeStrategy::FixedAnchor
        );
        assert_eq!(
            HardHardProbeStrategy::select_with_order(prediction_only, prediction_only, 0),
            HardHardProbeStrategy::Predictable
        );
        // order 2 tries birthday first.
        assert_eq!(
            HardHardProbeStrategy::select_with_order(with_anchor, with_anchor, 2),
            HardHardProbeStrategy::Birthday
        );
    }

    #[test]
    fn plan_digest_binds_both_sides() {
        let offer = offer_coord();
        let mut answer = offer.as_answer(70, "linear".to_string());
        answer.v2.as_mut().unwrap().remote = offer.v2.as_ref().unwrap().local;
        answer.v2.as_mut().unwrap().local = HardHardOfferParameters {
            socket_count: 4,
            prediction_count: 4,
            anchor_port: 40000,
        };
        let strategy = HardHardProbeStrategy::FixedAnchor;
        answer.v2.as_mut().unwrap().agreement = Some(HardHardAgreedPlan {
            strategy,
            digest: [0; 16],
        });

        let offered: Vec<SocketAddr> = (0..8)
            .map(|i| format!("1.2.3.4:{}", 40000 + i).parse().unwrap())
            .collect();
        let answered: Vec<SocketAddr> = offered[..4].to_vec();
        let digest = plan_digest(
            &offer,
            &answer,
            &offered,
            &answered,
            (5, 9),
            1_700_000_000,
            strategy,
        );
        assert!(digest.is_some());

        // Changing the registration sequence changes the digest.
        let other = plan_digest(
            &offer,
            &answer,
            &offered,
            &answered,
            (5, 10),
            1_700_000_000,
            strategy,
        );
        assert_ne!(digest, other);
    }
}
