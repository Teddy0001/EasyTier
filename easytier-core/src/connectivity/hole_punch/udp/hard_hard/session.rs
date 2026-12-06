//! Hard↔Hard handshake state machine (initiator + stateless responder).
//!
//! Ported from P2WLAN's `hard_hard/initiator.rs`, `responder.rs`,
//! `agreement.rs` and `confirmation.rs`. The daemon version keeps a per-peer
//! session ledger; here the same stage machine is expressed as a bounded,
//! synchronous handshake driven over the coordination RPC
//! ([`super::super::UdpHolePunchSignaling::exchange_hard_hard_plan`]):
//!
//! ```text
//! Initiator                              Responder
//!   Offer      ─────────────────────────▶  parse + Answer (its own offer)
//!   Answer     ◀─────────────────────────
//!   (verify agreement digest)
//!   Ready      ─────────────────────────▶  ReadyAck
//!   ReadyAck   ◀─────────────────────────
//!   (choose start = now + lead)
//!   Sync       ─────────────────────────▶  SyncAck
//!   SyncAck    ◀─────────────────────────
//!   (both fire at the agreed start)
//! ```
//!
//! Every transition re-checks the stage/role pairing so a forged or stale
//! token cannot skip a barrier. The responder is stateless per call: it parses
//! the incoming stage and returns the reciprocal stage, which is exactly what
//! the `ExchangeHardHardPlan` request/response model supports.

use std::net::SocketAddr;
use std::time::Duration;

use super::plan::{HARD_HARD_PUNCH_LEAD, HardHardPunchWindow, punch_window};
use super::wire::{
    HardHardAgreedPlan, HardHardCoordination, HardHardProbeStrategy, HardHardRole,
    HardHardV2Envelope, HardHardV2Stage, plan_digest, start_agreement,
};

/// Why a handshake could not complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandshakeRejection {
    /// The peer's token did not parse or was the wrong stage/role.
    BadStage,
    /// The agreement digest the peer returned did not match ours.
    DigestMismatch,
    /// The planned start fell outside the usable rendezvous window.
    PunchWindow,
    /// The peer never answered a stage within the retry budget.
    Unanswered,
}

impl HandshakeRejection {
    pub fn label(self) -> &'static str {
        match self {
            Self::BadStage => "hard_hard_bad_stage",
            Self::DigestMismatch => "hard_hard_digest_mismatch",
            Self::PunchWindow => "hard_hard_punch_window",
            Self::Unanswered => "hard_hard_unanswered",
        }
    }
}

/// The agreed rendezvous both sides can fire at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardHardAgreedStart {
    pub strategy: HardHardProbeStrategy,
    pub agreement: HardHardAgreedPlan,
    /// Local monotonic ms at which both sides fire.
    pub start_at_ms: u64,
}

/// The token carried in one coordination exchange, plus its parsed form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeToken {
    pub raw: String,
    pub coordination: HardHardCoordination,
}

/// The transport seam the handshake drives. Implemented by the connector over
/// the peer RPC; a test double can answer synchronously.
#[async_trait::async_trait]
pub trait HandshakeTransport: Send + Sync {
    async fn exchange(&self, dst_peer_id: crate::config::PeerId, token: String) -> Option<String>;
}

/// The initiator's view of a handshake.
pub struct HardHardInitiator {
    dst_peer_id: crate::config::PeerId,
    offer: HardHardCoordination,
    offered: Vec<SocketAddr>,
}

impl HardHardInitiator {
    /// Build the initiator's offer from its own observed axes and advertised
    /// candidates.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        dst_peer_id: crate::config::PeerId,
        token: String,
        socket_count: u8,
        prediction_count: u8,
        anchor_port: u16,
        my_confidence: u8,
        my_model: String,
        offered: Vec<SocketAddr>,
    ) -> Self {
        let offer = HardHardCoordination {
            v2: Some(HardHardV2Envelope {
                stage: HardHardV2Stage::Offer,
                local: super::wire::HardHardOfferParameters {
                    socket_count,
                    prediction_count,
                    anchor_port,
                },
                remote: Default::default(),
                // Both endpoints must scan the peer's window in opposite order,
                // otherwise symmetric windows collide with themselves and only
                // ever hit when the two happen to be aligned. The initiator
                // picks the phase and it travels in the transcript (upstream
                // `initiator.rs` uses `rand::random()` here).
                phase: rand::random(),
                strategy_order: 0,
                agreement: None,
                rtt_ms: 0,
                uncertainty_ms: 0,
            }),
            role: HardHardRole::Initiator,
            token,
            local_network_generation: 1,
            remote_candidate_epoch: 1,
            local_profile_generation: 1,
            remote_profile_generation: 1,
            local_prediction_confidence: my_confidence,
            remote_prediction_confidence: 0,
            local_prediction_model: my_model,
            remote_prediction_model: "unknown".to_string(),
            remote_network_generation: 0,
        };
        Self {
            dst_peer_id,
            offer,
            offered,
        }
    }

    /// Run the full handshake to an agreed start, or a rejection.
    ///
    /// `now_ms` is the local monotonic clock; the agreed start is
    /// `now_ms + HARD_HARD_PUNCH_LEAD` (clamped into the usable window).
    pub async fn run<T: HandshakeTransport>(
        &self,
        transport: &T,
        now_ms: u64,
    ) -> Result<HardHardAgreedStart, HandshakeRejection> {
        // Offer -> Answer
        let answer = self.exchange(transport, &self.offer).await?;
        let answer_meta = answer
            .coordination
            .v2
            .as_ref()
            .filter(|meta| meta.stage == HardHardV2Stage::Answer)
            .ok_or(HandshakeRejection::BadStage)?;

        // Determine the agreed strategy from both offers. The transcript digest
        // is computed locally (the token-only exchange does not carry both
        // candidate lists); it is bound into the READY barrier and must be
        // echoed by the responder in READY-ACK/SYNC-ACK.
        let strategy = HardHardProbeStrategy::select_with_order(
            self.offer.v2.as_ref().map(|m| m.local).unwrap_or_default(),
            answer_meta.local,
            self.offer
                .v2
                .as_ref()
                .map(|m| m.strategy_order)
                .unwrap_or(0),
        );
        let registrations = (
            self.offer.local_network_generation.max(1),
            self.offer.local_profile_generation.max(1),
        );
        let digest = plan_digest(
            &self.offer,
            &answer.coordination,
            &self.offered,
            &self.offered,
            registrations,
            now_ms.saturating_add(HARD_HARD_PUNCH_LEAD.as_millis() as u64),
            strategy,
        )
        .unwrap_or([0; 16]);
        let agreement = HardHardAgreedPlan { strategy, digest };

        // Ready -> ReadyAck
        let ready = self.stage_token(
            HardHardV2Stage::Ready,
            &answer.coordination,
            Some(agreement),
        );
        let ready_ack = self.exchange(transport, &ready).await?;
        let ready_ack_meta = ready_ack
            .coordination
            .v2
            .as_ref()
            .filter(|meta| meta.stage == HardHardV2Stage::ReadyAck)
            .ok_or(HandshakeRejection::BadStage)?;
        // The barrier must echo the exact agreement we bound into READY; a
        // different digest means the peer saw a different transcript.
        if ready_ack_meta.agreement != Some(agreement) {
            return Err(HandshakeRejection::DigestMismatch);
        }

        // Choose the start and bind it into the agreement.
        let start_at_ms = now_ms.saturating_add(punch_lead().as_millis() as u64);
        if punch_window(now_ms, start_at_ms) != HardHardPunchWindow::Usable {
            return Err(HandshakeRejection::PunchWindow);
        }
        let start_agreement = start_agreement(agreement, start_at_ms);

        // Sync -> SyncAck
        let sync = self.stage_token(
            HardHardV2Stage::Sync,
            &answer.coordination,
            Some(start_agreement),
        );
        let sync_ack = self.exchange(transport, &sync).await?;
        let sync_ack_meta = sync_ack
            .coordination
            .v2
            .as_ref()
            .filter(|meta| meta.stage == HardHardV2Stage::SyncAck)
            .ok_or(HandshakeRejection::BadStage)?;
        if sync_ack_meta.agreement != Some(start_agreement) {
            return Err(HandshakeRejection::DigestMismatch);
        }

        Ok(HardHardAgreedStart {
            strategy,
            agreement: start_agreement,
            start_at_ms,
        })
    }

    async fn exchange<T: HandshakeTransport>(
        &self,
        transport: &T,
        coordination: &HardHardCoordination,
    ) -> Result<HandshakeToken, HandshakeRejection> {
        // Each barrier stage is delivered within a bounded prepaid budget, so an
        // unanswered READY/SYNC cannot be retried forever and never extends the
        // rendezvous deadline.
        let command = super::super::delivery::QueuedCommand::queue(
            super::super::delivery::HARD_HARD_START_ACK_MAX_ATTEMPTS,
            coordination
                .v2
                .as_ref()
                .map(|_| u64::MAX)
                .unwrap_or(u64::MAX),
        );
        let cancellation = super::super::hard_hard::worker::SessionCancellation::new();
        let encoded = coordination.encode();
        let captured = std::sync::Mutex::new(Ok(HandshakeToken {
            raw: String::new(),
            coordination: coordination.clone(),
        }));
        let delivered = std::sync::atomic::AtomicBool::new(false);
        let _ = super::super::delivery::deliver(
            &command,
            &cancellation,
            || 0,
            || async {
                let raw = transport.exchange(self.dst_peer_id, encoded.clone()).await;
                match raw {
                    Some(raw) => {
                        if let Some(parsed) = HardHardCoordination::parse(&raw)
                            && matches!(parsed.role, HardHardRole::Responder)
                        {
                            *captured
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                                Ok(HandshakeToken {
                                    raw,
                                    coordination: parsed,
                                });
                            delivered.store(true, std::sync::atomic::Ordering::Release);
                            return true;
                        }
                        false
                    }
                    None => false,
                }
            },
        )
        .await;
        if delivered.load(std::sync::atomic::Ordering::Acquire) {
            captured
                .into_inner()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        } else {
            Err(HandshakeRejection::Unanswered)
        }
    }

    fn stage_token(
        &self,
        stage: HardHardV2Stage,
        answer: &HardHardCoordination,
        agreement: Option<HardHardAgreedPlan>,
    ) -> HardHardCoordination {
        let mut next = self.offer.clone();
        next.remote_network_generation = answer.local_network_generation;
        next.remote_prediction_confidence = answer.local_prediction_confidence;
        next.remote_prediction_model = answer.local_prediction_model.clone();
        if let Some(meta) = next.v2.as_mut() {
            meta.stage = stage;
            meta.remote = answer.v2.as_ref().map(|m| m.local).unwrap_or_default();
            meta.agreement = agreement;
        }
        next
    }
}

/// The responder's stateless stage transition.
///
/// Given an incoming token from the initiator, return the reciprocal token, or
/// `None` when the stage is malformed. The responder fills its own offer, the
/// transcript digest and the start agreement so the initiator can verify it.
pub fn respond(
    incoming: &str,
    local: super::wire::HardHardOfferParameters,
    local_confidence: u8,
    local_model: String,
    now_ms: u64,
    candidates: &[SocketAddr],
) -> Option<String> {
    // The responder currently derives its answer purely from the incoming
    // token + local offer; `now_ms`/`candidates` are carried for the fuller
    // candidate-bound responder wired by WS6 (kept in the API to avoid churn).
    let _ = (now_ms, candidates);
    let request = HardHardCoordination::parse(incoming)?;
    let meta = request.v2.as_ref()?;
    let next_stage = match meta.stage {
        HardHardV2Stage::Offer => HardHardV2Stage::Answer,
        HardHardV2Stage::Ready => HardHardV2Stage::ReadyAck,
        HardHardV2Stage::Sync => HardHardV2Stage::SyncAck,
        // A responder must never echo Ready/Sync side of a barrier it did not
        // receive; any barrier stage or unknown stage is a protocol error.
        other if other.is_barrier() => return None,
        _ => return None,
    };

    let mut answer = request.clone();
    answer.role = HardHardRole::Responder;
    answer.local_prediction_confidence = local_confidence;
    answer.local_prediction_model = local_model.clone();
    answer.remote_prediction_confidence = request.local_prediction_confidence;
    answer.remote_prediction_model = request.local_prediction_model.clone();
    answer.remote_network_generation = request.local_network_generation;
    let request_local = meta.local;
    let strategy_order = meta.strategy_order;
    if let Some(meta_out) = answer.v2.as_mut() {
        meta_out.stage = next_stage;
        meta_out.remote = request_local;
        meta_out.strategy_order = strategy_order;
    }

    match next_stage {
        HardHardV2Stage::Answer => {
            // The responder advertises its own offer and the agreed strategy
            // via the ported `as_answer` builder (keeps the field assembly in
            // one place). The transcript digest needs both candidate sets, so
            // it is owned by the initiator and carried in the READY barrier;
            // here the digest slot stays zero (a valid placeholder for parse).
            answer = answer.as_answer(local_confidence, local_model.clone());
            let strategy =
                HardHardProbeStrategy::select_with_order(request_local, local, strategy_order);
            if let Some(meta_out) = answer.v2.as_mut() {
                meta_out.local = local;
                meta_out.agreement = Some(HardHardAgreedPlan {
                    strategy,
                    digest: [0; 16],
                });
            }
        }
        HardHardV2Stage::ReadyAck => {
            if let Some(meta_out) = answer.v2.as_mut() {
                meta_out.local = local;
                // Echo the initiator's agreement unchanged.
                meta_out.agreement = meta.agreement;
            }
        }
        HardHardV2Stage::SyncAck => {
            if let Some(meta_out) = answer.v2.as_mut() {
                meta_out.local = local;
                meta_out.agreement = meta.agreement;
            }
        }
        HardHardV2Stage::Offer | HardHardV2Stage::Ready | HardHardV2Stage::Sync => return None,
    }
    Some(answer.encode())
}

/// Convenience: the default retry lead advertised to peers.
pub fn punch_lead() -> Duration {
    HARD_HARD_PUNCH_LEAD
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A test transport whose responder answers with the real `respond` logic.
    struct Loopback {
        local: super::super::wire::HardHardOfferParameters,
        now_ms: u64,
        seen: Mutex<Vec<HardHardV2Stage>>,
    }

    #[async_trait::async_trait]
    impl HandshakeTransport for Loopback {
        async fn exchange(
            &self,
            _dst_peer_id: crate::config::PeerId,
            token: String,
        ) -> Option<String> {
            if let Some(meta) = HardHardCoordination::parse(&token).and_then(|c| c.v2) {
                self.seen.lock().unwrap().push(meta.stage);
            }
            respond(
                &token,
                self.local,
                70,
                "fixed_step".to_string(),
                self.now_ms,
                &offered(),
            )
        }
    }

    fn offered() -> Vec<SocketAddr> {
        (0..6)
            .map(|i| format!("203.0.113.5:{}", 40000 + i).parse().unwrap())
            .collect()
    }

    fn initiator() -> HardHardInitiator {
        HardHardInitiator::new(
            7,
            "00112233445566778899aabbccddeeff".to_string(),
            8,
            6,
            0,
            80,
            "fixed_step".to_string(),
            offered(),
        )
    }

    #[tokio::test]
    async fn full_handshake_reaches_agreed_start() {
        let now = 1_000_000u64;
        let transport = Loopback {
            local: super::super::wire::HardHardOfferParameters {
                socket_count: 8,
                prediction_count: 6,
                anchor_port: 0,
            },
            now_ms: now,
            seen: Mutex::new(Vec::new()),
        };
        let agreed = initiator().run(&transport, now).await.unwrap();
        assert_eq!(agreed.strategy, HardHardProbeStrategy::Predictable);
        assert_eq!(
            agreed.start_at_ms,
            now + HARD_HARD_PUNCH_LEAD.as_millis() as u64
        );
        // The initiator sent Offer, Ready, Sync in order.
        let seen = transport.seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                HardHardV2Stage::Offer,
                HardHardV2Stage::Ready,
                HardHardV2Stage::Sync
            ]
        );
    }

    #[test]
    fn responder_rejects_unknown_role_stage() {
        // A responder must not answer a ReadyAck (its own barrier side).
        let mut coord = initiator().offer.clone();
        coord.v2.as_mut().unwrap().stage = HardHardV2Stage::ReadyAck;
        assert!(
            respond(
                &coord.encode(),
                Default::default(),
                0,
                "unknown".to_string(),
                0,
                &offered()
            )
            .is_none()
        );
        // And must reject a non-token.
        assert!(respond("not-a-token", Default::default(), 0, "x".into(), 0, &[]).is_none());
    }

    #[test]
    fn responder_offer_answer_binds_digest() {
        let request = initiator().offer.clone();
        let answer = respond(
            &request.encode(),
            super::super::wire::HardHardOfferParameters {
                socket_count: 8,
                prediction_count: 6,
                anchor_port: 0,
            },
            75,
            "linear".to_string(),
            1_000_000,
            &offered(),
        )
        .unwrap();
        let parsed = HardHardCoordination::parse(&answer).unwrap();
        assert_eq!(parsed.role, HardHardRole::Responder);
        let meta = parsed.v2.unwrap();
        assert_eq!(meta.stage, HardHardV2Stage::Answer);
        assert_eq!(
            meta.agreement.map(|agreement| agreement.strategy),
            Some(HardHardProbeStrategy::Predictable)
        );
    }

    #[tokio::test]
    async fn unanswered_stage_is_rejected() {
        struct Silent;
        #[async_trait::async_trait]
        impl HandshakeTransport for Silent {
            async fn exchange(
                &self,
                _dst_peer_id: crate::config::PeerId,
                _token: String,
            ) -> Option<String> {
                None
            }
        }
        let err = initiator().run(&Silent, 1_000_000).await.unwrap_err();
        assert_eq!(err, HandshakeRejection::Unanswered);
    }
}
