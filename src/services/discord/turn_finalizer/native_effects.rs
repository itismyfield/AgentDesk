use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use poise::serenity_prelude::MessageId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::Instrument;

use super::cleanup::schedule_input_reaction;
use super::native_control::capture_effect_row;
use super::terminal_handler::native_supply::native_completion::{
    CompletionPayload, TranscriptSubject, classifier_refusal, post_terminal_idle,
};
use super::terminal_handler::withdrawal_notice_expired;
use super::{Arc, ChannelId, SharedData, TurnKey};
use crate::db::turns::TerminalOutcome;
use crate::domain::human_input::native_source::Execution;
use crate::domain::provider::ProviderKind;
use crate::services::discord::native_owners::ChannelOwner;
use crate::services::discord::{
    inflight::{self, InflightEpisodePin, InflightTurnState, PersistedHostLocator},
    receipt_settle,
    runtime_store::durable_publish::{FlushStatus, flush_chain_before_publish},
    safety_refusal_card,
    turn_view_reconciler::TurnViewTarget,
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
    transcript_version: Option<crate::db::session_transcripts::NativeTranscriptRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    classifier_view: Option<Value>,
}

pub fn capture_evidence(
    owner: &Attempt,
    attempt: &AttemptId,
    evidence: &Evidence,
    row: Option<InflightTurnState>,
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
        LegacyDisposition::Executed | LegacyDisposition::Cancelled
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
            LegacyDisposition::Cancelled => Disposition::Cancelled,
            LegacyDisposition::WithdrawnNotExecuted => Disposition::Withdrawn,
            LegacyDisposition::TransferredUnverified => Disposition::Transferred,
            LegacyDisposition::OperatorReleased => {
                return Err("operator control requires a durable intent".into());
            }
        }
    };
    let transcript_digest = (disposition == Disposition::Executed
        && (attribution.owning_episode.is_some()
            || (evidence.transcript_end.is_some() && transcript_version.is_some())))
    .then(|| CompletionPayload::capture_digest(evidence))
    .flatten();
    let proof = CapturedProof {
        evidence: evidence.clone(),
        transcript_digest,
        transcript_version,
        classifier_view: None,
    };
    let confirmed_at = row
        .as_ref()
        .and_then(|row| row.terminal_receipt.map(|stamp| stamp.confirmed_at))
        .unwrap_or_else(chrono::Utc::now);
    let mut origins = row
        .as_ref()
        .and_then(|row| {
            row.provider_kind().map(|provider| {
                receipt_settle::receipt_origins(row, &provider, terminal_outcome(disposition))
            })
        })
        .unwrap_or_default();
    if row.is_none()
        && let Some(episode) = &attribution.owning_episode
    {
        origins = serde_json::from_value(
            episode
                .extra
                .get("execution")
                .ok_or("missing native context")?["input_origin_ids"]
                .clone(),
        )
        .map_err(|e| e.to_string())?;
        if disposition == Disposition::Executed {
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
            row: row
                .map(capture_effect_row)
                .transpose()
                .map_err(|error| error.to_string())?,
            origins,
            confirmed_at,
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
        Disposition::Transferred | Disposition::OperatorReleased => TerminalOutcome::Failed,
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
                cancel: |owner, id, row| {
                    Box::pin(super::native_control::cancel_owned(owner, id, row))
                },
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
        let confirmation = self
            .run(store.runtime_base(), &claim, None, &original, false)
            .await?;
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
        loop {
            let (claim, base, original, channel_id) = {
                let mut owner = channel.lock().await;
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
                (
                    claim,
                    owner.runtime_base().to_path_buf(),
                    original,
                    channel_id,
                )
            };
            let result = if ended
                && matches!(
                    claim.step(),
                    EffectStep::WithdrawalNotice | EffectStep::CloseRefusal
                ) {
                EffectConfirmation::Done
            } else {
                self.run(&base, &claim, Some(channel), &original, ended)
                    .await?
            };
            if matches!(
                claim.step(),
                EffectStep::ObserveAck | EffectStep::ReleaseLease
            ) {
                self.settle_original(channel_id, original, false).await?;
            }
            if claim.step() == EffectStep::ReleaseLease
                && let EffectReason::OperatorReleased {
                    hold_bound_notice: Some(id),
                } = &claim.capture().reason
            {
                let (token, id) = (self.shared.token_hash.clone(), *id);
                tokio::task::spawn_blocking(move || {
                    crate::services::discord::queue_io::retained_notice::confirm_native_hold_bound(
                        &token, id,
                    )
                })
                .await
                .map_err(|error| error.to_string())??;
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
                    schedule_input_reaction(self.shared, key, false, "native_cancelled_release");
                }
                !ended && can_receive && state.has_pending_reactions()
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
        let persistence = self
            .shared
            .queue_persistence_context(&self.shared.provider, channel);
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
        base: &std::path::Path,
        claim: &EffectClaim,
        owner: Option<&ChannelOwner>,
        original: &OriginalGroup,
        ended: bool,
    ) -> Result<EffectConfirmation, String> {
        use EffectConfirmation as Confirm;
        use EffectStep as Step;
        match claim.step() {
            Step::QueueEligible => return Ok(Confirm::Done),
            Step::ObserveAck => {
                if !ended
                    && claim.outcome().disposition == Disposition::Executed
                    && claim
                        .capture()
                        .proof
                        .as_ref()
                        .is_some_and(|p| p.get("transcript_version").is_some())
                {
                    let proof = claim_proof(claim)?;
                    if proof.evidence.transcript_end.is_some()
                        && let Some(expected) = proof.transcript_version
                    {
                        let ticket = proof.evidence.ticket.clone();
                        let payload =
                            CompletionPayload::replay(proof.evidence, proof.transcript_digest)
                                .await;
                        payload
                            .persist_exact(
                                self.shared,
                                TranscriptSubject::Input(&ticket),
                                Some(&expected),
                            )
                            .await?;
                    }
                }
                return Ok(Confirm::Done);
            }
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
            Step::TerminalReceipt | Step::Projection | Step::ReleaseLease => {}
        }
        let native = claim.capture().row.is_none();
        let row = if native {
            completion_context(self.shared, claim)?
        } else {
            claim_row(claim)?
        };
        let projection = || {
            let exact = serde_json::to_vec(&(
                claim.attempt(),
                &claim.target().execution_nonce,
                &row.updated_at,
                row.save_generation,
            ))
            .map_err(|error| error.to_string())?;
            Ok::<_, String>(blake3::hash(&exact))
        };
        match claim.step() {
            Step::TerminalReceipt => {
                let transcript = (claim.outcome().disposition == Disposition::Executed)
                    .then(|| claim_proof(claim))
                    .transpose()?;
                let pool = self
                    .shared
                    .pg_pool
                    .as_ref()
                    .ok_or("native receipt storage unavailable")?;
                receipt_settle::commit_native_receipt(
                    pool,
                    &row,
                    &claim.capture().origins,
                    claim.capture().confirmed_at,
                    terminal_outcome(claim.outcome().disposition),
                )
                .instrument(crate::logging::pg_census::path("native_completion.receipt"))
                .await?;
                let usage = if let Some(proof) = transcript.filter(|_| !ended) {
                    let CapturedProof {
                        evidence,
                        transcript_digest,
                        transcript_version,
                        ..
                    } = proof;
                    let session = evidence
                        .ticket
                        .source
                        .as_ref()
                        .ok_or("native transcript source not captured")?
                        .session_id
                        .clone();
                    let transcript = CompletionPayload::replay(evidence, transcript_digest).await;
                    transcript
                        .persist_exact(
                            self.shared,
                            TranscriptSubject::Episode(
                                &row,
                                owner.map(|value| (value, claim.attempt())),
                                &session,
                            ),
                            transcript_version.as_ref(),
                        )
                        .await?;
                    transcript.usage
                } else {
                    Default::default()
                };
                if native || claim.outcome().disposition != Disposition::OperatorReleased {
                    post_terminal_idle(self.shared, &row, usage).await;
                }
                Ok(Confirm::Done)
            }
            Step::Projection if native || ended => Ok(EffectConfirmation::ProjectionRetired),
            Step::Projection => {
                let effect = Some(projection()?);
                let shared = Arc::clone(self.shared);
                let base = base.to_path_buf();
                tokio::task::spawn_blocking(move || stage_projection(&shared, &base, &row, effect))
                    .await
                    .map_err(|error| error.to_string())?
            }
            Step::ReleaseLease if native || ended => {
                super::native_control::release_lease(self.shared, claim, &row, original, ended)
                    .await
            }
            Step::ReleaseLease => {
                let effect = projection()?;
                let base = base.to_path_buf();
                let row = tokio::task::spawn_blocking(move || {
                    discard_projection(&base, &row, effect)?;
                    Ok::<_, String>(row)
                })
                .await
                .map_err(|error| error.to_string())??;
                let confirmation =
                    super::native_control::release_lease(self.shared, claim, &row, original, ended)
                        .await?;
                if claim.outcome().disposition == Disposition::OperatorReleased
                    && let Some(pool) = &self.shared.pg_pool
                    && let Some(session) = super::operator_release::release_session_key(
                        &self.shared.token_hash,
                        &self.shared.provider,
                        Some(&row),
                        row.tmux_session_name.as_deref(),
                    )
                {
                    let episode = claim.episode().ok_or("native release without a primary")?;
                    crate::db::dispatched_sessions::idle_released_turn_pg(
                        pool,
                        &session,
                        self.shared.provider.as_str(),
                        &episode.turn_nonce,
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                }
                Ok(confirmation)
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

fn claim_row(claim: &EffectClaim) -> Result<InflightTurnState, String> {
    let row = claim
        .capture()
        .row
        .as_ref()
        .ok_or("native primary row missing")?;
    let row: InflightTurnState =
        serde_json::from_value(row.clone()).map_err(|error| error.to_string())?;
    let episode = claim.episode().ok_or("native primary episode missing")?;
    if claim.channel() != row.channel_id
        || episode.user_message_id != row.user_msg_id
        || episode.generation != row.born_generation
        || row.turn_nonce.as_deref() != Some(episode.turn_nonce.as_str())
        || claim
            .target()
            .execution()
            .is_none_or(|execution| row.native_execution() != Some(execution))
    {
        return Err("native primary row changed".into());
    }
    Ok(row)
}

fn projection_path(
    base: &Path,
    row: &InflightTurnState,
) -> Result<(ProviderKind, PathBuf), String> {
    let provider = row
        .provider_kind()
        .ok_or("native projection provider missing")?;
    let path = inflight::inflight_state_path(
        &base.join("runtime/discord_inflight"),
        &provider,
        row.channel_id,
    );
    Ok((provider, path))
}

fn lock_projection(path: &Path) -> Result<impl Drop, String> {
    if !path
        .parent()
        .is_some_and(|parent| parent.canonicalize().as_deref().ok() == Some(parent))
    {
        return Err("unverified_directory".into());
    }
    inflight::lock_inflight_state_path(path)
}

fn retirement_path(path: &Path, effect: blake3::Hash) -> PathBuf {
    path.with_extension(format!("json.{}.retiring", effect.to_hex()))
}

fn read(path: &Path) -> io::Result<(InflightTurnState, File)> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "projection is not a regular file",
        ));
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw)?;
    if inflight::raw_before_start_receipt(&raw) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "start_receipt"));
    }
    let row = inflight::parse_inflight_state_content(&raw)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok((row.native_projection(), file))
}

fn ordered(row: &InflightTurnState) -> Option<(u64, i64, u64, u64)> {
    if row.rebind_origin
        || row.channel_id == 0
        || row.effective_finalizer_turn_id() == 0
        || row.born_generation == 0
        || row.save_generation == 0
        || row.updated_at.is_empty()
        || row.runtime_kind_unknown_on_disk
        || matches!(row.host_locator, Some(PersistedHostLocator::Unknown(_)))
        || row
            .turn_nonce
            .as_ref()
            .is_none_or(|nonce| nonce.trim().is_empty())
        || row.native_execution().is_none()
    {
        return None;
    }
    Some((
        row.born_generation,
        inflight::parse_started_at_unix(&row.started_at)?,
        row.user_msg_id,
        row.save_generation,
    ))
}

fn same_projection(expected: &InflightTurnState, current: &InflightTurnState) -> bool {
    !current.runtime_kind_unknown_on_disk
        && current.provider == expected.provider
        && current.channel_id == expected.channel_id
        && current.user_msg_id == expected.user_msg_id
        && current.effective_finalizer_turn_id() == expected.effective_finalizer_turn_id()
        && current.born_generation == expected.born_generation
        && current.turn_nonce == expected.turn_nonce
        && current.same_native_execution(expected)
        && current.session_key == expected.session_key
        && current.hosted_record_id == expected.hosted_record_id
        && current.host_locator == expected.host_locator
        && current.native_stop_user_pin == expected.native_stop_user_pin
        && current.session_id == expected.session_id
        && current.output_path == expected.output_path
        && current.started_at == expected.started_at
        && current.turn_start_offset == expected.turn_start_offset
        && current.pending_circuit_evidence.is_empty()
}

fn flush(base: &Path, path: &Path) -> Result<(), String> {
    match flush_chain_before_publish(base, path) {
        FlushStatus::Flushed => Ok(()),
        status => Err(format!("native projection parent durability: {status:?}")),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn stage_projection_for_tests(
    shared: &Arc<SharedData>,
    base: &Path,
    expected: &InflightTurnState,
    effect: blake3::Hash,
) -> Result<EffectConfirmation, String> {
    stage_projection(shared, base, expected, Some(effect))
}

fn stage_projection(
    shared: &Arc<SharedData>,
    base: &Path,
    expected: &InflightTurnState,
    effect: Option<blake3::Hash>,
) -> Result<EffectConfirmation, String> {
    let (provider, path) = projection_path(base, expected)?;
    let path = path.as_path();
    if effect.is_none() && !path.try_exists().map_err(|error| error.to_string())? {
        return Ok(EffectConfirmation::ProjectionRetired);
    }
    let mut anchor = None;
    {
        let _lock = lock_projection(path)?;
        let retired = effect.map(|id| retirement_path(path, id));
        let ((row, file), staged) = match read(path) {
            Ok(row) => (row, false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(retired) = &retired else {
                    return Ok(EffectConfirmation::ProjectionRetired);
                };
                (read(retired).map_err(|error| error.to_string())?, true)
            }
            Err(error) => return Err(error.to_string()),
        };
        if retired.is_none() {
            if !InflightEpisodePin::from_state(expected)
                .is_same_episode_as(&InflightEpisodePin::from_state(&row))
                || !inflight::InflightTurnIdentity::from_state(expected).matches_state(&row)
                || row.session_key != expected.session_key
                || row.effective_finalizer_turn_id() != expected.effective_finalizer_turn_id()
                || ((expected.tmux_execution_nonce.is_some()
                    || row.hosted_execution_nonce.is_some()
                    || row.tmux_execution_nonce.is_some())
                    && !row.same_native_execution(expected))
            {
                return Ok(EffectConfirmation::ProjectionRetired);
            }
            if row.rebind_origin
                || row.runtime_kind_unknown_on_disk
                || matches!(row.host_locator, Some(PersistedHostLocator::Unknown(_)))
                || !row.pending_circuit_evidence.is_empty()
            {
                return Err("protected native projection".into());
            }
        } else {
            let (Some(prior), Some(current)) = (ordered(expected), ordered(&row)) else {
                return Err("unverified_identity".into());
            };
            if row.provider != expected.provider || row.channel_id != expected.channel_id {
                return Err("unverified_identity".into());
            }
            if row.turn_nonce != expected.turn_nonce {
                if staged || current <= prior {
                    return Err("unproven_successor".into());
                }
                file.sync_all().map_err(|error| error.to_string())?;
                flush(base, path)?;
                return Ok(EffectConfirmation::ProjectionSuperseded);
            }
        }
        if row.restart_mode.is_some()
            && !row.drain_before(crate::services::discord::runtime_store::process_generation())
        {
            return Err("planned_restart".into());
        }
        if retired.is_some() && !same_projection(expected, &row) {
            return Err("native_runtime_changed".into());
        }
        file.sync_all().map_err(|error| error.to_string())?;
        if !staged {
            if let Some(retired) = &retired
                && !matches!(fs::symlink_metadata(retired), Err(error) if error.kind() == io::ErrorKind::NotFound)
            {
                return Err("native projection retirement name already exists".into());
            }
            if !shared.stage_native_placeholder(&provider, &row, &mut anchor) {
                return Err("native placeholder retirement deferred".into());
            }
            inflight::log_inflight_remove(
                &provider,
                row.channel_id,
                row.user_msg_id,
                "native_projection_retirement",
                path,
            );
            match retired {
                Some(retired) => inflight::rename_locked_row(path, &retired),
                None => inflight::unlink_locked_row(path),
            }
            .map_err(|error| error.to_string())?;
        }
        flush(base, path)?;
        inflight::row_removed::removed(path, Some(InflightEpisodePin::from_state(&row)));
    }
    if let Some(id) = anchor {
        shared.retry_native_placeholder(expected.channel_id, id);
    }
    Ok(EffectConfirmation::ProjectionRetired)
}

fn discard_projection(
    base: &Path,
    expected: &InflightTurnState,
    effect: blake3::Hash,
) -> Result<(), String> {
    let (_, path) = projection_path(base, expected)?;
    let _lock = lock_projection(&path)?;
    let retired = retirement_path(&path, effect);
    match read(&retired) {
        Ok((row, _)) if same_projection(expected, &row) => {
            inflight::unlink_locked_row(&retired).map_err(|error| error.to_string())?;
        }
        Ok(_) => return Err("retired projection does not match its committed effect".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    flush(base, &path)
}

impl crate::services::discord::shared_state::ChannelOwners {
    pub async fn import_delivery(
        &self,
        shared: &SharedData,
        delivery: &crate::services::turn_orchestrator::native_settlement::Delivery,
    ) -> Result<Arc<ChannelOwner>, String> {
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
        drop(store);
        Ok(owner)
    }
}

impl ChannelOwner {
    pub async fn receipt_committed(
        self: Arc<Self>,
        shared: &Arc<SharedData>,
        delivery: crate::services::turn_orchestrator::native_settlement::Delivery,
    ) -> Result<(), String> {
        use crate::services::turn_orchestrator::native_settlement::DeliveryEvent;
        self.lock()
            .await
            .delivery_event(DeliveryEvent::Receipt(delivery))
            .await
            .map_err(|e| format!("{e:?}"))?;
        let shared = shared.clone();
        tokio::spawn(async move {
            drain_reactions(&shared, &self).await;
        });
        Ok(())
    }
}

pub(super) async fn drain_reactions(shared: &Arc<SharedData>, owner: &ChannelOwner) {
    use crate::services::discord::turn_view_reconciler::TurnViewDelivery;
    use crate::services::turn_orchestrator::native_settlement::DeliveryEvent;
    let _driver = owner.reactions.lock().await;
    let work = owner.lock().await.pending_reactions();
    for (delivery, id) in work {
        let channel = ChannelId::new(delivery.channel);
        let message = MessageId::new(id);
        match shared
            .turn_view_reconciler
            .confirm_consumed(shared, channel, message)
            .await
        {
            TurnViewDelivery::Failed => continue,
            TurnViewDelivery::FailedPermanent => {
                tracing::warn!(
                    channel_id = channel.get(),
                    message = id,
                    "native reaction unavailable"
                );
                continue;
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

pub fn execution_context(row: &InflightTurnState) -> serde_json::Value {
    serde_json::json!({
        "session_key": row.session_key,
        "channel_name": row.channel_name,
        "logical_channel_id": row.logical_channel_id,
        "thread_id": row.thread_id,
        "thread_title": row.thread_title,
        "worktree_path": row.worktree_path,
        "followup_reply_context": row.followup_reply_context,
        "started_at": row.started_at,
        "turn_start_offset": row.turn_start_offset,
        "user_text": row.user_text,
        "input_origin_ids": row.input_origin_ids,
        "dispatch_id": row.dispatch_id,
        "routine_presentation": row.routine_presentation,
        "replay_receipt_id": row.replay_receipt_id,
        "replay_hold_reasons": row.replay_hold_reasons,
        "tmux_session_name": row.tmux_session_name,
        "request_owner_user_id": row.request_owner_user_id
    })
}

fn completion_context(
    shared: &SharedData,
    claim: &EffectClaim,
) -> Result<InflightTurnState, String> {
    fn field<T: serde::de::DeserializeOwned>(context: &Value, name: &str) -> Result<T, String> {
        serde_json::from_value(context[name].clone()).map_err(|error| format!("{name}: {error}"))
    }
    let episode = claim.episode().ok_or("missing native episode")?;
    let context = &episode
        .extra
        .get("execution")
        .ok_or("missing native context")?;
    let mut row = InflightTurnState::new(
        shared.provider.clone(),
        claim.channel(),
        field(context, "channel_name")?,
        field(context, "request_owner_user_id")?,
        episode.user_message_id,
        0,
        field(context, "user_text")?,
        None,
        field(context, "tmux_session_name")?,
        None,
        None,
        0,
    );
    row.born_generation = episode.generation;
    row.turn_nonce = Some(episode.turn_nonce.clone());
    match claim
        .target()
        .execution()
        .ok_or("native execution missing")?
    {
        Execution::Herdr(nonce) => row.hosted_execution_nonce = Some(nonce.into()),
        Execution::Tmux { owner, nonce } => {
            row.tmux_session_name = Some(owner.into());
            row.tmux_execution_nonce = Some(nonce.into());
        }
    }
    row.session_key = field(context, "session_key")?;
    row.logical_channel_id = field(context, "logical_channel_id")?;
    row.thread_id = field(context, "thread_id")?;
    row.thread_title = field(context, "thread_title")?;
    row.worktree_path = field(context, "worktree_path")?;
    row.followup_reply_context = field(context, "followup_reply_context")?;
    row.started_at = field(context, "started_at")?;
    row.turn_start_offset = field(context, "turn_start_offset")?;
    row.input_origin_ids = field(context, "input_origin_ids")?;
    row.dispatch_id = field(context, "dispatch_id")?;
    row.routine_presentation = field(context, "routine_presentation")?;
    row.replay_receipt_id = field(context, "replay_receipt_id")?;
    row.replay_hold_reasons = field(context, "replay_hold_reasons")?;
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_abort_advances_only_its_own_ledger_turn() {
        let mut expected = InflightTurnState::new(
            ProviderKind::Codex,
            20,
            None,
            7,
            21,
            22,
            "prompt".into(),
            None,
            None,
            None,
            None,
            0,
        );
        expected.turn_nonce = Some("own-turn".into());
        expected.hosted_execution_nonce = Some("own-execution".into());
        expected.born_generation = 4;
        assert_eq!(
            expected.native_execution(),
            Some(Execution::Herdr("own-execution"))
        );
        assert!(same_projection(&expected, &expected));

        let mut candidates = std::array::from_fn::<_, 5, _>(|_| expected.clone());
        candidates[0].turn_nonce = Some("other-turn".into());
        candidates[1].user_msg_id += 1;
        candidates[2].turn_nonce = None;
        candidates[3].born_generation += 1;
        candidates[4].hosted_execution_nonce = Some("other-execution".into());
        for candidate in candidates {
            assert!(!same_projection(&expected, &candidate));
        }
    }
}
