use poise::serenity_prelude::MessageId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::Instrument;

use super::cleanup::schedule_input_reaction;
use super::execution_context::ExecutionContext;
use super::terminal_handler::native_supply::native_completion::{
    CompletionPayload, NativeEnd, classifier_refusal, post_terminal_idle,
};
use super::terminal_handler::withdrawal_notice_expired;
use super::{Arc, ChannelId, SharedData, TurnKey};
use crate::db::turns::TerminalOutcome;
use crate::services::discord::native_owners::ChannelOwner;
use crate::services::discord::{
    receipt_settle, safety_refusal_card, turn_view_reconciler::TurnViewTarget,
};
use crate::services::tui_input::human_frame::history::v2::native::{
    Disposition as LegacyDisposition, proof::Evidence,
};
#[cfg(any(test, feature = "test-support"))]
use crate::services::turn_orchestrator::native_settlement::ChannelStore;
use crate::services::turn_orchestrator::native_settlement::{
    Attempt, AttemptId, Command, Control, Disposition, EffectCapture, EffectClaim,
    EffectConfirmation, EffectReason, EffectStep, OriginalGroup, Outcome,
};

#[cfg(any(test, feature = "test-support"))]
pub fn port_for_tests(
    channel: u64,
    shared: Arc<SharedData>,
    bindings: Arc<dyn crate::services::tui_o::writer::binding::BindingEvents>,
) -> crate::services::tui_o::writer::actor::native_input::NativePort {
    super::active_supply::port(channel, shared, bindings)
}

#[derive(Serialize, Deserialize)]
struct CapturedProof {
    evidence: Evidence,
    transcript_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transcript_version: Option<crate::db::session_transcripts::NativeTranscriptRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    classifier_view: Option<Value>,
}

pub fn capture_evidence(
    owner: &Attempt,
    attempt: &AttemptId,
    evidence: &Evidence,
    classifier: Option<[u64; 2]>,
    transcript_version: Option<crate::db::session_transcripts::NativeTranscriptRevision>,
    active: bool,
) -> Result<(Command, EffectCapture), String> {
    let attribution = owner
        .attribution
        .as_ref()
        .ok_or("native attribution missing")?;
    let source = evidence
        .ticket
        .source
        .as_ref()
        .ok_or("native source missing")?;
    if evidence.namespace != attempt.namespace
        || attribution.key.attempt.nonce != attempt.key
        || evidence.ticket.channel_id == 0
        || serde_json::from_value(evidence.ticket.key.to_value())
            .ok()
            .as_ref()
            != Some(&attribution.key)
        || evidence.ticket.owning_episode != attribution.owning_episode
        || source.target["execution_nonce"].as_str()
            != Some(attribution.key.attempt.target.execution_nonce.as_str())
        || source.provider != attribution.key.attempt.provider
    {
        return Err("native effect source or attempt changed".into());
    }

    if matches!(
        evidence.disposition,
        LegacyDisposition::Executed | LegacyDisposition::Failed | LegacyDisposition::Cancelled
    ) {
        let bound = owner
            .phase
            .source()
            .ok_or("native completion source not committed")?;
        let member = evidence
            .membership_range
            .ok_or("native completion membership missing")?;
        let closer = evidence
            .closer_range
            .ok_or("native completion closer missing")?;
        let [start, end] = bound.range;
        if bound.owner != evidence.ticket.channel_id
            || source.transcript.to_str() != Some(bound.source.path.as_str())
            || source.file[1] != bound.source.ino
            || evidence.membership_row.as_deref().is_none_or(str::is_empty)
            || !(start <= member.0
                && member.0 < member.1
                && member.1 <= closer.0
                && closer.0 < closer.1
                && closer.1 <= end)
            || evidence.range != (member.1, closer.1)
            || owner.phase.receipts().is_none_or(|rows| {
                !rows.values().any(|receipt| {
                    receipt.source == bound.source
                        && receipt.generation == bound.generation
                        && (receipt.row, receipt.end) == member
                })
            })
        {
            return Err("native completion membership or closer not committed".into());
        }
    }

    let supersedes = match owner.phase.barrier() {
        Some(
            barrier
            @ crate::services::turn_orchestrator::native_settlement::Barrier::ForeignPrompt(
                _,
            ),
        ) if evidence.disposition == LegacyDisposition::Cancelled => Some(
            barrier
                .verified_interrupt(evidence)
                .ok_or("native interrupt proof changed")?,
        ),
        _ => None,
    };
    let detected = if source.provider == "claude"
        && supersedes.is_none()
        && (classifier.is_some() || active)
    {
        match classifier_refusal(owner, evidence, classifier) {
            Err(error) if classifier.is_none() => {
                tracing::warn!(channel_id = evidence.ticket.channel_id, %error, "native classifier scan unavailable");
                None
            }
            result => result?,
        }
    } else {
        None
    };
    if classifier.is_some() && detected.is_none() {
        return Err("native classifier does not match the committed member".into());
    }
    let reason = detected.map_or(EffectReason::Outcome, |notice_key| {
        EffectReason::ClassifierRefused { notice_key }
    });
    let disposition = if matches!(&reason, EffectReason::ClassifierRefused { .. }) {
        Disposition::Cancelled
    } else {
        match evidence.disposition {
            LegacyDisposition::Executed => Disposition::Executed,
            LegacyDisposition::Failed => Disposition::Failed,
            LegacyDisposition::Cancelled => Disposition::Cancelled,
            LegacyDisposition::WithdrawnNotExecuted => Disposition::Withdrawn,
            LegacyDisposition::TransferredUnverified => Disposition::Transferred,
            LegacyDisposition::OperatorReleased => {
                return Err("operator control requires a durable intent".into());
            }
        }
    };
    let captured = (disposition.ran() && attribution.owning_episode.is_some())
        .then(|| CompletionPayload::capture_digest(evidence))
        .flatten();
    let proof = CapturedProof {
        evidence: evidence.clone(),
        transcript_digest: captured.as_ref().map(|(digest, _)| digest.clone()),
        source_digest: captured.and_then(|(_, digest)| digest),
        transcript_version,
        classifier_view: None,
    };
    let mut origins: Vec<String> = Vec::new();
    if let Some(episode) = &attribution.owning_episode {
        origins = serde_json::from_value(
            episode
                .extra
                .get("execution")
                .ok_or("missing native context")?["input_origin_ids"]
                .clone(),
        )
        .map_err(|e| e.to_string())?;
        if disposition.ran() {
            let ids: Vec<_> = attribution
                .original_group()
                .1
                .iter()
                .flat_map(|item| &item.sources)
                .map(|s| s.message_id)
                .collect();
            origins.extend(receipt_settle::delivery_origins(
                evidence.ticket.channel_id,
                episode.user_message_id,
                &ids,
            ));
        }
    }
    let outcome = Outcome {
        disposition,
        range: Some([evidence.range.0, evidence.range.1]),
    };
    let command = match supersedes {
        Some(proof) => Command::CommitSuperseded {
            proof,
            range: outcome.range,
        },
        None => Command::CommitOutcome(outcome),
    };
    Ok((
        command,
        EffectCapture {
            joined: Vec::new(),
            row: None,
            origins,
            confirmed_at: chrono::Utc::now(),
            reason,
            proof: Some(serde_json::to_value(proof).map_err(|error| error.to_string())?),
        },
    ))
}

#[cfg(any(test, feature = "test-support"))]
pub async fn pin_classifier_view_for_tests(
    shared: &SharedData,
    capture: &mut EffectCapture,
) -> Result<(), String> {
    pin_classifier_view(shared, capture).await
}

pub(super) async fn pin_classifier_view(
    shared: &SharedData,
    capture: &mut EffectCapture,
) -> Result<(), String> {
    if !matches!(capture.reason, EffectReason::ClassifierRefused { .. }) {
        return Ok(());
    }
    let proof = capture
        .proof
        .as_mut()
        .ok_or("native classifier source proof missing")?;
    let ticket: crate::services::tui_input::human_frame::history::v2::native::Ticket =
        serde_json::from_value(proof["evidence"]["ticket"].clone())
            .map_err(|error| error.to_string())?;
    let input = ticket
        .key
        .primary()
        .filter(|input| *input != 0)
        .ok_or("native classifier original missing")?;
    let queued = ticket
        .key
        .queued_generation()
        .ok_or("native classifier queue generation missing")?;
    let pending = ticket
        .owning_episode
        .as_ref()
        .map_or(queued, |episode| episode.generation);
    let target = TurnViewTarget::intake_user_message(
        ChannelId::new(ticket.channel_id),
        MessageId::new(input),
    );
    if let Some(view) = shared
        .turn_view_reconciler
        .capture_classifier_view(shared, target, (pending, queued))
        .await?
    {
        proof["classifier_view"] = view;
    }
    Ok(())
}

fn terminal_outcome(disposition: Disposition) -> TerminalOutcome {
    match disposition {
        Disposition::Executed | Disposition::ClosedEpisode => TerminalOutcome::Completed,
        Disposition::Withdrawn | Disposition::Cancelled => TerminalOutcome::Cancelled,
        Disposition::Transferred | Disposition::OperatorReleased | Disposition::Failed => {
            TerminalOutcome::Failed
        }
        Disposition::Abstained => TerminalOutcome::Empty,
    }
}

impl crate::services::discord::shared_state::ChannelOwners {
    pub fn new(
        root: crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot,
    ) -> Result<Self, crate::services::turn_orchestrator::native_settlement::StoreError> {
        use crate::services::discord::native_owners::Effects;
        Self::with_effects(
            root,
            Effects {
                drive: |shared, owner, id| {
                    Box::pin(async move { NativeEffectPorts::new(shared).drive(owner, id).await })
                },
                cancel: |owner, id| Box::pin(super::native_control::cancel_owned(owner, id)),
            },
        )
    }
}

pub struct NativeEffectPorts<'a> {
    shared: &'a Arc<SharedData>,
}

impl<'a> NativeEffectPorts<'a> {
    pub fn new(shared: &'a Arc<SharedData>) -> Self {
        Self { shared }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn dispatch(
        &self,
        store: &mut ChannelStore,
        id: &AttemptId,
    ) -> Result<Option<EffectStep>, String> {
        let root = crate::services::discord::runtime_store::agentdesk_root()
            .and_then(|root| root.canonicalize().ok());
        if root.as_deref() != Some(store.runtime_base()) {
            return Err("native effect runtime root changed".into());
        }
        let Some(claim) = store
            .claim_effect(id)
            .await
            .map_err(|error| format!("{error:?}"))?
        else {
            return Ok(None);
        };
        let step = claim.step();
        let original = store
            .settlement()
            .attempt(id)
            .ok_or("native effect attempt missing")?
            .attribution
            .as_ref()
            .ok_or("native effect original missing")?
            .original_group();
        let confirmation = self.run(&claim, None, &original, false).await?;
        let wake = (step == EffectStep::QueueEligible).then(|| {
            (
                claim.channel(),
                claim.episode().map(|episode| episode.user_message_id),
            )
        });
        store
            .ack_effect(claim, confirmation)
            .await
            .map_err(|error| format!("{error:?}"))?;
        if let Some((channel, message)) = wake
            && store.settlement().queue_eligible(id)
        {
            self.wake(channel, message).await;
        }
        Ok(Some(step))
    }

    pub async fn drive(&self, channel: &ChannelOwner, id: &AttemptId) -> Result<bool, String> {
        self.drive_execution(channel, id, false).await
    }

    pub async fn drive_execution(
        &self,
        channel: &ChannelOwner,
        id: &AttemptId,
        ended: bool,
    ) -> Result<bool, String> {
        let _driver = channel.drive.lock().await;
        let mut observed = channel.lock().await.settlement().revision();
        let result = self.drive_claims(channel, id, ended, &mut observed).await;
        if result.is_err() {
            retry_after_publication(self.shared, channel, observed, Some(id.clone()), ended).await;
        }
        result
    }

    async fn drive_claims(
        &self,
        channel: &ChannelOwner,
        id: &AttemptId,
        ended: bool,
        observed: &mut u64,
    ) -> Result<bool, String> {
        loop {
            let (claim, original, channel_id) = {
                let mut owner = channel.lock().await;
                *observed = owner.settlement().revision();
                let Some(input) = owner.settlement().attempt(id) else {
                    return Ok(false);
                };
                let attr = input
                    .attribution
                    .as_ref()
                    .ok_or("native effect original missing")?;
                let original = attr.original_group();
                let channel_id = owner.settlement().channel();
                if !owner
                    .settlement()
                    .pending_effects()
                    .any(|(attempt, _)| attempt == id)
                {
                    use crate::services::turn_orchestrator::native_settlement::AttemptPhase;
                    let retired = matches!(input.phase, AttemptPhase::Retired { .. });
                    let ready = matches!(input.phase, AttemptPhase::CleanupDone { .. });
                    let message = attr
                        .owning_episode
                        .as_ref()
                        .map(|episode| episode.user_message_id);
                    drop(owner);
                    if ready {
                        self.settle_original(channel_id, original, true).await?;
                        let mut owner = channel.lock().await;
                        let wake = !ended && owner.settlement().queue_eligible(id);
                        owner
                            .retire_effect(id)
                            .await
                            .map_err(|e| format!("{e:?}"))?;
                        drop(owner);
                        super::live_turn::changed(self.shared, channel_id);
                        if wake {
                            self.wake(channel_id, message).await;
                        }
                    }
                    return Ok(retired || ready);
                }
                if !owner.settlement().effect_ready(id) {
                    return Ok(false);
                }
                let claim = owner
                    .claim_effect(id)
                    .await
                    .map_err(|error| format!("{error:?}"))?
                    .ok_or("committed native effect claim missing")?;
                *observed = owner.settlement().revision();
                (claim, original, channel_id)
            };
            let result = if ended
                && matches!(
                    claim.step(),
                    EffectStep::WithdrawalNotice | EffectStep::CloseRefusal
                ) {
                EffectConfirmation::Done
            } else {
                self.run(&claim, Some(channel), &original, ended).await?
            };
            if matches!(
                claim.step(),
                EffectStep::ObserveAck | EffectStep::ReleaseLease
            ) {
                self.settle_original(channel_id, original, false).await?;
            }
            let can_receive = matches!(
                claim.step(),
                EffectStep::TerminalReceipt | EffectStep::ObserveAck
            );
            if !ended
                && can_receive
                && claim.outcome().disposition == Disposition::Executed
                && let Some(retire) = safety_refusal_card::reset(channel_id, None)
            {
                retire.await;
            }
            let drain = {
                let mut state = channel.lock().await;
                let released = result == EffectConfirmation::LeaseReleased && !claim.superseded();
                let target = claim.episode().map(|e| (e.user_message_id, e.generation));
                state
                    .ack_effect(claim, result)
                    .await
                    .map_err(|error| format!("{error:?}"))?;
                if released
                    && let Some((message, generation)) = target
                    && let Some(input) = state.settlement().attempt(id)
                    && matches!(input.phase.control(), Some(Control::Cancelled { .. }))
                {
                    let key = TurnKey::new(ChannelId::new(channel_id), message, generation);
                    schedule_input_reaction(self.shared, key, "native_cancelled_release");
                }
                can_receive && state.has_pending_reactions()
            };
            if drain
                && let Some(owner) = self
                    .shared
                    .restart
                    .native_channel_owners
                    .get()
                    .and_then(|owners| owners.opened(channel_id))
            {
                let shared = Arc::clone(self.shared);
                tokio::spawn(async move {
                    drain_reactions(&shared, &owner).await;
                });
            }
        }
    }

    async fn settle_original(
        &self,
        channel: u64,
        original: OriginalGroup,
        acknowledged: bool,
    ) -> Result<(), String> {
        let channel = ChannelId::new(channel);
        let mailbox = self.shared.mailbox(channel);
        let persistence = self.shared.queue_persistence_context(&self.shared.provider);
        mailbox.v2_ensure_channel(&persistence, channel).await?;
        mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("native original queue not adopted")?;
                let (attempt, followers) = original;
                if acknowledged {
                    owner.ack_native_terminal(&attempt, &followers)
                } else {
                    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
                    owner.settle_native(&attempt, &followers, now)
                }
            })
            .await
    }

    async fn wake(&self, channel: u64, message: Option<u64>) {
        use crate::services::discord::turn_completion_events::publish_queue_eligible_completion_event;
        let channel = ChannelId::new(channel);
        if let Some(mailbox) = self.shared.mailbox_peek(channel)
            && mailbox.try_snapshot().await.is_ok_and(|current| {
                current.cancel_token.is_none() && current.pending_user_dispatch.is_none()
            })
        {
            publish_queue_eligible_completion_event(self.shared, channel, message);
        }
    }

    async fn run(
        &self,
        claim: &EffectClaim,
        owner: Option<&ChannelOwner>,
        original: &OriginalGroup,
        ended: bool,
    ) -> Result<EffectConfirmation, String> {
        use EffectConfirmation as Confirm;
        use EffectStep as Step;
        match claim.step() {
            Step::QueueEligible | Step::ObserveAck => return Ok(Confirm::Done),
            Step::WithdrawalNotice => {
                self.withdrawal(claim).await?;
                return Ok(Confirm::Done);
            }
            Step::CloseRefusal => {
                let notice_key = self.close_refusal(claim).await?;
                safety_refusal_card::refused(
                    claim.channel(),
                    notice_key,
                    self.shared.serenity_http_or_token_fallback(),
                );
                return Ok(Confirm::Done);
            }
            Step::Projection => return Ok(Confirm::ProjectionRetired),
            Step::TerminalReceipt | Step::ReleaseLease => {}
        }
        match claim.step() {
            Step::TerminalReceipt => {
                let turn = ExecutionContext::of_claim(&self.shared.provider, claim)?;
                let transcript = (claim.outcome().disposition.ran())
                    .then(|| claim_proof(claim))
                    .transpose()?;
                let pool = self
                    .shared
                    .pg_pool
                    .as_ref()
                    .ok_or("native receipt storage unavailable")?;
                let completion = if let Some(proof) = transcript {
                    let source = proof.evidence.ticket.source.as_ref();
                    let session = source.map(|source| source.session_id.clone());
                    let payload = CompletionPayload::replay(
                        proof.evidence,
                        proof.transcript_digest,
                        proof.source_digest,
                    )
                    .await;
                    Some((payload, session, proof.transcript_version))
                } else {
                    None
                };
                receipt_settle::commit_native_receipt(
                    pool,
                    &turn,
                    &claim.capture().origins,
                    claim.capture().confirmed_at,
                    terminal_outcome(claim.outcome().disposition),
                    completion
                        .as_ref()
                        .map(|(payload, ..)| payload.usage)
                        .filter(|usage| *usage != Default::default()),
                )
                .instrument(crate::logging::pg_census::path("native_completion.receipt"))
                .await?;
                let usage = if let Some((payload, session, revision)) = completion {
                    let session = session.ok_or("native transcript source not captured")?;
                    payload
                        .persist_exact(
                            self.shared,
                            &turn,
                            owner.map(|value| (value, claim.attempt())),
                            revision.as_ref(),
                            NativeEnd {
                                session: &session,
                                outcome: terminal_outcome(claim.outcome().disposition),
                                retired_host: ended,
                            },
                        )
                        .await?;
                    if ended {
                        Default::default()
                    } else {
                        payload.usage
                    }
                } else {
                    Default::default()
                };
                post_terminal_idle(self.shared, &turn, usage).await;
                Ok(Confirm::Done)
            }
            Step::ReleaseLease => {
                super::native_control::release_lease(self.shared, claim, original, ended).await
            }
            _ => Err("unsupported native effect".into()),
        }
    }

    async fn withdrawal(&self, claim: &EffectClaim) -> Result<(), String> {
        use crate::services::message_outbox::{
            OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
        };
        let proof = claim_proof(claim)?;
        if withdrawal_notice_expired(claim.ticket().input, chrono::Utc::now().timestamp_millis()) {
            return Ok(());
        }
        let pool = self
            .shared
            .pg_pool
            .as_ref()
            .ok_or("native withdrawal outbox unavailable")?;
        let target = format!("channel:{}", claim.channel());
        let exact = serde_json::to_vec(&(&proof.evidence.namespace, &proof.evidence.ticket))
            .map_err(|error| error.to_string())?;
        let key = format!("native-withdrawal:{}", blake3::hash(&exact));
        enqueue_outbox_pg_returning_id_with_persistent_dedupe(
            pool,
            OutboxMessage {
                target: &target,
                content: "입력이 실행 전에 철회되었습니다.",
                bot: self.shared.provider.as_str(),
                source: "retained_input_notice",
                reason_code: None,
                session_key: Some(&key),
            },
        )
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
    }

    async fn close_refusal<'c>(&self, claim: &'c EffectClaim) -> Result<&'c str, String> {
        let EffectReason::ClassifierRefused { notice_key } = &claim.capture().reason else {
            return Err("native classifier result not verified".into());
        };
        let proof = claim_proof(claim)?;
        let member = proof
            .evidence
            .membership_row
            .as_deref()
            .ok_or("native classifier membership missing")?;
        if notice_key.strip_suffix("#safety_classifier") != Some(member)
            || claim.outcome().disposition != Disposition::Cancelled
        {
            return Err("native classifier result changed".into());
        }
        let Some(view) = proof.classifier_view else {
            return Ok(notice_key);
        };
        if proof.evidence.ticket.key.primary() != Some(claim.ticket().input) {
            return Err("native classifier original changed".into());
        }
        let queued = proof
            .evidence
            .ticket
            .key
            .queued_generation()
            .ok_or("native classifier queue generation missing")?;
        let pending = claim.episode().map_or(queued, |episode| episode.generation);
        let target = TurnViewTarget::intake_user_message(
            ChannelId::new(claim.channel()),
            MessageId::new(claim.ticket().input),
        );
        self.shared
            .turn_view_reconciler
            .close_classifier_view(self.shared, target, (pending, queued), view)
            .await?;
        Ok(notice_key)
    }
}

fn claim_proof(claim: &EffectClaim) -> Result<CapturedProof, String> {
    let proof = claim
        .capture()
        .proof
        .as_ref()
        .ok_or("native effect source proof missing")?;
    let proof: CapturedProof =
        serde_json::from_value(proof.clone()).map_err(|error| error.to_string())?;
    let ticket = &proof.evidence.ticket;
    if proof.evidence.namespace != claim.attempt().namespace
        || ticket.channel_id != claim.channel()
        || ticket.owning_episode.as_ref() != claim.episode()
        || ticket.key.nonce() != Some(claim.attempt().key.as_str())
        || ticket
            .source
            .as_ref()
            .and_then(|source| source.execution())
            .is_none_or(|execution| claim.target().execution() != Some(execution))
        || claim.outcome().range != Some([proof.evidence.range.0, proof.evidence.range.1])
    {
        return Err("native effect source proof changed".into());
    }
    Ok(proof)
}

impl crate::services::discord::shared_state::ChannelOwners {
    pub async fn import_delivery(
        &self,
        shared: &SharedData,
        delivery: &crate::services::turn_orchestrator::native_settlement::Delivery,
    ) -> Result<(Arc<ChannelOwner>, bool), String> {
        use crate::services::turn_orchestrator::native_settlement::DeliveryEvent;
        let owner = self.channel(delivery.channel).await?;
        let mut store = owner.lock().await;
        if store.namespace() != format!("{}/{}", shared.provider.as_str(), shared.token_hash) {
            return Err("native delivery namespace changed".into());
        }
        store
            .delivery_event(DeliveryEvent::Import(delivery.clone()))
            .await
            .map_err(|e| format!("{e:?}"))?;
        let awaits_receipt = store.awaits_receipt(delivery);
        drop(store);
        Ok((owner, awaits_receipt))
    }
}

impl ChannelOwner {
    pub async fn receipt_committed(
        self: Arc<Self>,
        shared: &Arc<SharedData>,
        unreceived: Option<crate::services::turn_orchestrator::native_settlement::Delivery>,
    ) -> Result<(), String> {
        use crate::services::turn_orchestrator::native_settlement::DeliveryEvent;
        if let Some(delivery) = unreceived {
            self.lock()
                .await
                .delivery_event(DeliveryEvent::Receipt(delivery))
                .await
                .map_err(|e| format!("{e:?}"))?;
        }
        let shared = shared.clone();
        tokio::spawn(async move {
            drain_reactions(&shared, &self).await;
        });
        Ok(())
    }
}

async fn retry_after_publication(
    shared: &Arc<SharedData>,
    owner: &ChannelOwner,
    observed: u64,
    id: Option<AttemptId>,
    ended: bool,
) {
    let mut store = owner.lock().await;
    let channel = store.settlement().channel();
    super::active_supply::watch_execution(shared, channel);
    let weak = Arc::downgrade(shared);
    store.after_next_publication(observed, id.clone(), ended, move || {
        if let Some(shared) = weak.upgrade() {
            retry_committed_debt(shared, channel, id, ended);
        }
    });
}

fn retry_committed_debt(shared: Arc<SharedData>, channel: u64, id: Option<AttemptId>, ended: bool) {
    tokio::spawn(async move {
        let Some(owner) = shared
            .restart
            .native_channel_owners
            .get()
            .and_then(|owners| owners.opened(channel))
        else {
            return;
        };
        if let Some(id) = id {
            if let Err(detail) = NativeEffectPorts::new(&shared)
                .drive_execution(&owner, &id, ended)
                .await
            {
                tracing::debug!(channel, %detail, "native committed effect pending");
            }
        } else {
            drain_reactions(&shared, &owner).await;
        }
    });
}

pub(super) async fn drain_reactions(shared: &Arc<SharedData>, owner: &ChannelOwner) {
    use crate::services::discord::turn_view_reconciler::TurnViewDelivery;
    use crate::services::turn_orchestrator::native_settlement::DeliveryEvent;
    let _driver = owner.reactions.lock().await;
    let (work, observed) = {
        let store = owner.lock().await;
        (store.pending_reactions(), store.settlement().revision())
    };
    for (delivery, id) in work {
        let channel = ChannelId::new(delivery.channel);
        let message = MessageId::new(id);
        let view = &shared.turn_view_reconciler;
        let marked = if delivery.stopped {
            view.confirm_stopped(shared, channel, message).await
        } else {
            view.confirm_consumed(shared, channel, message).await
        };
        match marked {
            TurnViewDelivery::Failed => {
                retry_after_publication(shared, owner, observed, None, false).await;
                continue;
            }
            TurnViewDelivery::FailedPermanent => {
                retry_after_publication(shared, owner, observed, None, false).await;
                tracing::warn!(
                    channel_id = channel.get(),
                    message = id,
                    "native reaction unavailable"
                );
                continue;
            }
            TurnViewDelivery::Delivered => {}
        }
        let acknowledged = owner
            .lock()
            .await
            .delivery_event(DeliveryEvent::Ack(delivery, id))
            .await;
        if let Err(error) = acknowledged {
            retry_after_publication(shared, owner, observed, None, false).await;
            tracing::warn!(
                channel_id = channel.get(),
                message = id,
                ?error,
                "native reaction acknowledgement failed"
            );
            return;
        }
    }
}
