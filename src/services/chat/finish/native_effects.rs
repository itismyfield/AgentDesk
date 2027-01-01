use crate::domain::ids::MessageId;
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
use crate::services::chat::native_owners::ChannelOwner;
use crate::services::chat::{marks::TurnViewTarget, receipt_settle};
use crate::services::tui_input::human_frame::history::v2::native::{
    Disposition as LegacyDisposition, proof::Evidence,
};
use crate::services::turn_orchestrator::PendingQueueItem;
use crate::services::turn_orchestrator::native_settlement::{
    Attempt, AttemptId, Command, Control, Disposition, EffectCapture, EffectClaim,
    EffectConfirmation, EffectReason, EffectStep, OriginalGroup, Outcome,
};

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
    let detected = if source.provider == "claude" && supersedes.is_none() && active {
        classifier_refusal(owner, evidence).unwrap_or_else(|error| {
            tracing::warn!(channel_id = evidence.ticket.channel_id, %error, "native classifier scan unavailable");
            None
        })
    } else {
        None
    };
    let disposition = if detected.is_some() {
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
    let reason = if let Some(notice_key) = detected {
        EffectReason::ClassifierRefused { notice_key }
    } else if attribution.owning_episode.is_none()
        && matches!(disposition, Disposition::Cancelled | Disposition::Failed)
    {
        EffectReason::Unanswered
    } else {
        EffectReason::Outcome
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
            origins.extend(receipt_settle::delivery_origins(
                evidence.ticket.channel_id,
                attribution,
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

pub async fn pin_classifier_view(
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

pub(super) fn ops_episode(
    episode: Option<&crate::domain::human_input::native_source::Episode>,
) -> bool {
    episode
        .and_then(|episode| episode.extra.get("execution"))
        .as_ref()
        .and_then(|value| value["input_origin_ids"].as_array())
        .is_some_and(|ids| {
            ids.len() == 1
                && ids[0]
                    .as_str()
                    .is_some_and(crate::domain::agent_handoff::is_ops_origin)
        })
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

pub(super) enum EffectProgress {
    Settled,
    Pending,
    NoticePending(EffectStep, String),
}

pub struct NativeEffectPorts<'a> {
    pub(super) shared: &'a Arc<SharedData>,
}

impl SharedData {
    pub fn native_effects(self: &Arc<Self>) -> NativeEffectPorts<'_> {
        NativeEffectPorts { shared: self }
    }
}

impl NativeEffectPorts<'_> {
    pub(super) async fn untold_inputs(
        &self,
        channel: ChannelId,
        only: Option<String>,
    ) -> Result<Vec<(String, Vec<PendingQueueItem>)>, String> {
        let shared = self.shared;
        let mailbox = shared.mailbox(channel);
        let persistence = shared.queue_persistence_context(&shared.provider);
        mailbox.v2_ensure_channel(&persistence, channel).await?;
        mailbox
            .v2_request(move |slot| {
                let queue = slot.as_mut().ok_or("native queue unavailable")?;
                queue.recover()?;
                use crate::services::turn_orchestrator::queued_head::HeadPhase;
                let head = queue.snapshot.head_injection.iter().filter_map(|input| {
                    let key = &input.attempt.as_ref()?.nonce;
                    (only.as_ref() == Some(key) && input.phase != HeadPhase::Reserved)
                        .then(|| (key.clone(), input.members().cloned().collect()))
                });
                let held = queue.snapshot.retained_inputs.iter().rev();
                Ok(held
                    .filter_map(|entry| {
                        let key = entry.untold_native()?;
                        if only.as_ref().is_some_and(|wanted| wanted != &key) {
                            return None;
                        }
                        Some((key, entry.input.members().cloned().collect::<Vec<_>>()))
                    })
                    .chain(head)
                    .collect())
            })
            .await
    }

    async fn notify_unanswered(
        &self,
        claim: &EffectClaim,
        original: &OriginalGroup,
    ) -> Result<Option<String>, String> {
        let channel = ChannelId::new(claim.channel());
        let inputs = self
            .untold_inputs(channel, Some(claim.attempt().key.clone()))
            .await?;
        let mut failure = None;
        for (_, items) in inputs {
            if !matches!(
                claim.capture().reason,
                EffectReason::Unanswered | EffectReason::Unconfirmed
            ) && !items.iter().any(|item| item.resumed_from.is_some())
            {
                continue;
            }
            for source in original.1.iter().flat_map(|member| &member.sources) {
                let message = source.message_id;
                let item = items.iter().find(|item| {
                    item.message_id == message || item.source_message_ids.contains(&message)
                });
                if let Err(error) = self
                    .shared
                    .unanswered_input_notice(
                        channel,
                        message,
                        item.cloned(),
                        claim.capture().reason == EffectReason::Unconfirmed,
                    )
                    .await
                {
                    failure.get_or_insert(error);
                }
            }
        }
        Ok(failure)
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
        match self.drive_effects(channel, id, ended).await? {
            EffectProgress::Settled => Ok(true),
            EffectProgress::Pending => Ok(false),
            EffectProgress::NoticePending(EffectStep::ReleaseLease, detail) => {
                tracing::warn!(attempt = %id.key, %detail, "native resend notice pending");
                Ok(false)
            }
            EffectProgress::NoticePending(_, detail) => Err(detail),
        }
    }

    pub(super) async fn drive_effects(
        &self,
        channel: &ChannelOwner,
        id: &AttemptId,
        ended: bool,
    ) -> Result<EffectProgress, String> {
        let _driver = channel.drive.lock().await;
        loop {
            let (claim, original, channel_id, cleared) = {
                let mut owner = channel.lock().await;
                let Some(input) = owner.settlement().attempt(id) else {
                    return Ok(EffectProgress::Pending);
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
                    return Ok(if retired || ready {
                        EffectProgress::Settled
                    } else {
                        EffectProgress::Pending
                    });
                }
                if !owner.settlement().effect_ready(id) {
                    return Ok(EffectProgress::Pending);
                }
                let claim = owner
                    .claim_effect(id)
                    .await
                    .map_err(|error| format!("{error:?}"))?
                    .ok_or("committed native effect claim missing")?;
                let cleared = owner
                    .settlement()
                    .clear_fence()
                    .is_some_and(|fence| fence.covers(id));
                (claim, original, channel_id, cleared)
            };
            let step = claim.step();
            let can_receive = matches!(step, EffectStep::TerminalReceipt | EffectStep::ObserveAck);
            let closing = matches!(step, EffectStep::ReleaseLease | EffectStep::ObserveAck);
            let pending = if closing
                && !cleared
                && (matches!(
                    claim.capture().reason,
                    EffectReason::Unanswered | EffectReason::Unconfirmed
                ) || claim.outcome().disposition == Disposition::Cancelled
                    && claim.episode().is_some())
                && !ops_episode(claim.episode())
            {
                Box::pin(self.notify_unanswered(&claim, &original)).await?
            } else {
                None
            };
            if step == EffectStep::ObserveAck
                && let Some(detail) = pending
            {
                return Ok(EffectProgress::NoticePending(step, detail));
            }
            let result = if pending.is_some() {
                super::native_control::release_lease(self.shared, &claim, &original, ended, true)
                    .await?
            } else if ended
                && matches!(
                    step,
                    EffectStep::WithdrawalNotice | EffectStep::CloseRefusal
                )
            {
                EffectConfirmation::Done
            } else {
                self.run(&claim, channel, &original, ended).await?
            };
            if closing && pending.is_none() {
                self.settle_original(channel_id, original, false).await?;
            }
            if !ended
                && can_receive
                && claim.outcome().disposition == Disposition::Executed
                && let Some(retire) = (self
                    .shared
                    .messenger(ChannelId::new(channel_id))
                    .safety_reset)(channel_id)
            {
                retire.await;
            }
            let drain = {
                let mut state = channel.lock().await;
                let released = result == EffectConfirmation::LeaseReleased && !claim.superseded();
                let target = claim.episode().map(|e| (e.user_message_id, e.generation));
                if pending.is_none() {
                    state
                        .ack_effect(claim, result)
                        .await
                        .map_err(|error| format!("{error:?}"))?;
                }
                if released
                    && let Some((message, generation)) = target
                    && let Some(input) = state.settlement().attempt(id)
                    && matches!(input.phase.control(), Some(Control::Cancelled { .. }))
                {
                    let key = TurnKey::new(ChannelId::new(channel_id), message, generation);
                    schedule_input_reaction(self.shared, key, "native_cancelled_release");
                }
                !ended && can_receive && state.has_pending_reactions()
            };
            if let Some(detail) = pending {
                return Ok(EffectProgress::NoticePending(step, detail));
            }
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
        use crate::services::chat::turn_completion_events::publish_queue_eligible_completion_event;
        let channel = ChannelId::new(channel);
        if let Some(mailbox) = self.shared.mailbox_peek(channel)
            && mailbox
                .try_snapshot()
                .await
                .is_ok_and(|current| current.cancel_token.is_none())
        {
            publish_queue_eligible_completion_event(self.shared, channel, message);
        }
    }

    async fn run(
        &self,
        claim: &EffectClaim,
        owner: &ChannelOwner,
        original: &OriginalGroup,
        ended: bool,
    ) -> Result<EffectConfirmation, String> {
        use EffectConfirmation as Confirm;
        use EffectStep as Step;
        let receipt_pool = || {
            self.shared
                .pg_pool
                .as_ref()
                .ok_or("native receipt storage unavailable")
        };
        match claim.step() {
            Step::ObserveAck => {
                use crate::db::turns::{
                    TurnReceipt, discord_delivery_origin, record_native_turn_receipt,
                };
                if claim.outcome().disposition.ran()
                    && let Some(delivery) = claim.delivery()
                {
                    let marker = |id| discord_delivery_origin(delivery.channel, id);
                    let origins: Vec<_> = delivery.messages.iter().copied().map(marker).collect();
                    let confirmed_at = claim.capture().confirmed_at;
                    let instant = confirmed_at.to_rfc3339();
                    let receipt = TurnReceipt {
                        turn_id: &marker(delivery.primary),
                        channel_id: &delivery.channel.to_string(),
                        agent_id: None,
                        provider: self.shared.provider.as_str(),
                        session_key: None,
                        started_at: Some(&instant),
                        consumed_origin_ids: &origins,
                        outcome: terminal_outcome(claim.outcome().disposition),
                        confirmed_at,
                    };
                    record_native_turn_receipt(receipt_pool()?, &receipt, None, None)
                        .instrument(crate::logging::pg_census::path("native_completion.receipt"))
                        .await
                        .map_err(|error| error.to_string())?;
                }
                Ok(Confirm::Done)
            }
            Step::QueueEligible => Ok(Confirm::Done),
            Step::WithdrawalNotice => {
                if original.1.len() != 1 || !ops_episode(claim.episode()) {
                    self.withdrawal(claim).await?;
                }
                Ok(Confirm::Done)
            }
            Step::CloseRefusal => {
                let notice_key = self.close_refusal(claim).await?;
                (self
                    .shared
                    .messenger(ChannelId::new(claim.channel()))
                    .safety_refused)(&self.shared.http, claim.channel(), notice_key);
                Ok(Confirm::Done)
            }
            Step::Projection => Ok(Confirm::ProjectionRetired),
            Step::TerminalReceipt => {
                let turn = ExecutionContext::of_claim(&self.shared.provider, claim)?;
                let transcript = (claim.outcome().disposition.ran())
                    .then(|| claim_proof(claim))
                    .transpose()?;
                let pool = receipt_pool()?;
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
                    let persist = payload.persist_exact(
                        self.shared,
                        &turn,
                        (owner, claim.attempt()),
                        revision.as_ref(),
                        NativeEnd {
                            session: &session,
                            outcome: terminal_outcome(claim.outcome().disposition),
                            retired_host: ended,
                        },
                    );
                    Box::pin(persist).await?;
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
                super::native_control::release_lease(self.shared, claim, original, ended, false)
                    .await
            }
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
                content: "시작 전에 취소했어요.",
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

impl crate::services::chat::shared_state::ChannelOwners {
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

pub(super) async fn drain_reactions(shared: &Arc<SharedData>, owner: &ChannelOwner) {
    use crate::services::chat::marks::{TurnViewDelivery, TurnViewState};
    use crate::services::turn_orchestrator::native_settlement::DeliveryEvent;
    use TurnViewState::{Completed, Stopped};
    let _driver = owner.reactions.lock().await;
    let work = owner.lock().await.pending_reactions();
    for (delivery, id) in work {
        let channel = ChannelId::new(delivery.channel);
        let message = MessageId::new(id);
        let view = &shared.turn_view_reconciler;
        let state = if delivery.stopped { Stopped } else { Completed };
        let marked = view.native_marker(shared, channel, message, state).await;
        match marked {
            TurnViewDelivery::Failed => continue,
            TurnViewDelivery::FailedPermanent => {
                tracing::warn!(
                    channel_id = channel.get(),
                    message = id,
                    "native reaction unavailable"
                );
            }
            TurnViewDelivery::Delivered => {}
        }
        if let Err(error) = owner
            .lock()
            .await
            .delivery_event(DeliveryEvent::Ack(delivery, id))
            .await
        {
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
