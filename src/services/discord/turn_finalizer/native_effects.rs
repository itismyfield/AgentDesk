use std::{
    cmp::Ordering,
    fs::File,
    io::{Read, Seek, SeekFrom},
};

use poise::serenity_prelude::MessageId;
use serde::{Deserialize, Serialize};
use tracing::Instrument;

use super::terminal_handler::{
    NativeCleanup,
    native_supply::native_completion::{CompletionPayload, capture_stamp},
    withdrawal_notice_expired,
};
use super::{Arc, ChannelId, SharedData};
use crate::db::turns::TerminalOutcome;
use crate::services::discord::{
    inflight::{
        InflightTurnState, PersistedHostLocator, clear_store::NativeProjectionRetirement,
        parse_started_at_unix,
    },
    receipt_settle, turn_view_reconciler,
};
use crate::services::provider::ProviderKind;
use crate::services::tui_input::human_frame::history::v2::native::{
    Disposition as LegacyDisposition, proof::Evidence,
};
use crate::services::tui_o::{
    shadow::{CapturedRecord, ShadowProvider, UnitKind, capture::MAX_PARTIAL_BYTES},
    writer::pieces::{Derived, UnitDeriver},
};
use crate::services::turn_orchestrator::native_settlement::{
    Attempt, AttemptId, AttemptPhase, ChannelSettlement, ChannelStore, Command, Disposition,
    EffectCapture, EffectClaim, EffectConfirmation, EffectReason, EffectStep, Outcome, ReceiptKind,
};

#[derive(Serialize, Deserialize)]
struct CapturedProof {
    evidence: Evidence,
    transcript: Option<CompletionPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transcript_version: Option<crate::db::session_transcripts::NativeTranscriptRevision>,
}

pub fn capture_result(
    state: &ChannelSettlement,
    attempt: &AttemptId,
    work: &NativeCleanup,
) -> Result<(Command, EffectCapture), String> {
    capture(state, attempt, work, None)
}

pub fn capture_classifier_result(
    state: &ChannelSettlement,
    attempt: &AttemptId,
    work: &NativeCleanup,
    refusal: [u64; 2],
) -> Result<(Command, EffectCapture), String> {
    capture(state, attempt, work, Some(refusal))
}

fn capture(
    state: &ChannelSettlement,
    attempt: &AttemptId,
    work: &NativeCleanup,
    classifier: Option<[u64; 2]>,
) -> Result<(Command, EffectCapture), String> {
    let owner = state
        .attempt(attempt)
        .ok_or("native effect attempt missing")?;
    let (admission, row) = work.effect_parts();
    let evidence = &admission.evidence;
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
        || serde_json::from_value(evidence.ticket.key.clone())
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

    let reason = match classifier {
        Some(range) => EffectReason::ClassifierRefused {
            notice_key: classifier_refusal(owner, evidence, range)?
                .ok_or("native classifier does not match the committed member")?,
        },
        None => EffectReason::Outcome,
    };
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
    let transcript = (disposition == Disposition::Executed && row.is_some())
        .then(|| CompletionPayload::capture(evidence))
        .transpose()?;
    let proof = CapturedProof {
        evidence: evidence.clone(),
        transcript,
        transcript_version: None,
    };
    let confirmed_at = row
        .and_then(|row| row.terminal_receipt.map(|stamp| stamp.confirmed_at))
        .unwrap_or_else(chrono::Utc::now);
    let origins = row
        .and_then(|row| {
            row.provider_kind().map(|provider| {
                receipt_settle::receipt_origins(row, &provider, terminal_outcome(disposition))
            })
        })
        .unwrap_or_default();
    let outcome = Outcome {
        disposition,
        range: Some([evidence.range.0, evidence.range.1]),
    };
    Ok((
        Command::CommitOutcome(outcome),
        EffectCapture {
            row: row
                .map(serde_json::to_value)
                .transpose()
                .map_err(|error| error.to_string())?,
            origins,
            confirmed_at,
            reason,
            proof: Some(serde_json::to_value(proof).map_err(|error| error.to_string())?),
        },
    ))
}

fn classifier_refusal(
    owner: &Attempt,
    evidence: &Evidence,
    refusal: [u64; 2],
) -> Result<Option<String>, String> {
    let [refusal_start, end] = refusal;
    let (Some(source), Some(member), Some((start, member_end))) = (
        evidence.ticket.source.as_ref(),
        evidence.membership_row.as_deref(),
        evidence.membership_range,
    ) else {
        return Ok(None);
    };
    if source.provider != "claude"
        || refusal_start < member_end
        || refusal_start >= end
        || end > evidence.range.1
        || !matches!(
            evidence.disposition,
            LegacyDisposition::Cancelled | LegacyDisposition::Executed
        )
    {
        return Ok(None);
    }
    let Some(row) = owner
        .phase
        .receipts()
        .and_then(|rows| rows.get(&ReceiptKind::User))
    else {
        return Ok(None);
    };
    if row.row != start
        || row.end != member_end
        || row.source.ino != source.file[1]
        || source.transcript.to_str() != Some(row.source.path.as_str())
        || source
            .transcript
            .components()
            .any(|part| part.as_os_str() == "subagents")
    {
        return Ok(None);
    }
    let len = end
        .checked_sub(start)
        .filter(|len| *len <= MAX_PARTIAL_BYTES as u64)
        .ok_or("native classifier proof exceeds capture budget")?;
    let mut file = File::open(&source.transcript).map_err(|error| error.to_string())?;
    let stamp = capture_stamp(source, &file)?;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| error.to_string())?;
    let mut raw = Vec::new();
    (&mut file)
        .take(len)
        .read_to_end(&mut raw)
        .map_err(|error| error.to_string())?;
    if raw.len() as u64 != len || capture_stamp(source, &file)? != stamp {
        return Err("native classifier source changed".into());
    }
    let key = format!("{member}#safety_classifier");
    let mut deriver = UnitDeriver::new(evidence.ticket.channel_id, ShadowProvider::Claude);
    let mut offset = start;
    for bytes in raw.split_inclusive(|byte| *byte == b'\n') {
        let next = offset + bytes.len() as u64;
        let line = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        if (offset == start && line.iter().all(u8::is_ascii_whitespace)) || !bytes.ends_with(b"\n")
        {
            return Ok(None);
        }
        if !line.iter().all(u8::is_ascii_whitespace) {
            let value: serde_json::Value =
                serde_json::from_slice(line).map_err(|error| error.to_string())?;
            if value["sessionId"]
                .as_str()
                .is_some_and(|id| id != source.session_id)
                || (offset == start
                    && (next != member_end || value["uuid"].as_str() != Some(member)))
            {
                return Ok(None);
            }
            let record = CapturedRecord {
                start: offset,
                end: next,
                line: line.to_vec(),
            };
            let piece = deriver.derive(&record).into_iter().any(|derived| {
                matches!(derived, Derived::Piece(piece) if piece.unit_key.kind == UnitKind::Body && piece.unit_key.native_key == key)
            });
            if [offset, next] == refusal {
                let known =
                    value["type"] == "system" && value["subtype"] == "model_refusal_no_fallback";
                return Ok((known && piece).then_some(key));
            }
        }
        offset = next;
    }
    Ok(None)
}

fn terminal_outcome(disposition: Disposition) -> TerminalOutcome {
    match disposition {
        Disposition::Executed => TerminalOutcome::Completed,
        Disposition::Withdrawn | Disposition::Cancelled => TerminalOutcome::Cancelled,
        Disposition::Transferred | Disposition::OperatorReleased => TerminalOutcome::Failed,
        Disposition::Abstained => TerminalOutcome::Empty,
    }
}

pub struct NativeEffectPorts<'a> {
    shared: &'a Arc<SharedData>,
    work: Option<&'a NativeCleanup>,
}

impl<'a> NativeEffectPorts<'a> {
    pub fn new(shared: &'a Arc<SharedData>, work: Option<&'a NativeCleanup>) -> Self {
        Self { shared, work }
    }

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
        if store.is_activated() && store.namespace() != format!("claude/{}", self.shared.token_hash)
        {
            return Err("native revert settlement namespace changed".into());
        }
        if store.is_activated()
            && store
                .settlement()
                .attempt(id)
                .is_some_and(|input| matches!(input.phase, AttemptPhase::CleanupDone { .. }))
        {
            self.settle_original(store, id, true).await?;
            store
                .retire_effect(id)
                .await
                .map_err(|error| format!("{error:?}"))?;
            return Ok(None);
        }
        let Some(claim) = store
            .claim_effect(id)
            .await
            .map_err(|error| format!("{error:?}"))?
        else {
            return Ok(None);
        };
        let step = claim.step();
        let confirmation = self.run(store, &claim).await?;
        if store.is_activated() && matches!(step, EffectStep::ObserveAck | EffectStep::ReleaseLease)
        {
            self.settle_original(store, id, false).await?;
        }
        if store.is_activated()
            && step == EffectStep::ReleaseLease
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
            && !store.is_activated()
            && store.settlement().queue_eligible(id)
        {
            self.wake(channel, message).await;
        }
        Ok(Some(step))
    }

    async fn settle_original(
        &self,
        store: &ChannelStore,
        id: &AttemptId,
        acknowledge: bool,
    ) -> Result<(), String> {
        let owner = store
            .settlement()
            .attempt(id)
            .and_then(|attempt| attempt.attribution.as_ref())
            .ok_or("native effect original missing")?;
        let key = owner.key.clone();
        let members: Vec<_> = std::iter::once(key.identity.clone())
            .chain(owner.followers.iter().cloned())
            .collect();
        let channel = ChannelId::new(store.settlement().channel());
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            self.shared,
            &ProviderKind::Claude,
            channel,
        );
        let mailbox = self.shared.mailbox(channel);
        mailbox
            .v2_ensure_revert_channel(&persistence, channel)
            .await?;
        mailbox
            .v2_request(move |slot| {
                let slot = slot.as_mut().ok_or("native original queue not adopted")?;
                if acknowledge {
                    slot.ack_native_terminal(&key, &members)
                } else {
                    slot.settle_native(
                        &key,
                        &members,
                        chrono::Utc::now().timestamp_millis().max(0) as u64,
                    )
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
        store: &ChannelStore,
        claim: &EffectClaim,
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
                self.close_refusal(claim).await?;
                return Ok(Confirm::Done);
            }
            Step::TerminalReceipt | Step::Projection | Step::ReleaseLease => {}
        }
        let row = claim_row(claim)?;
        if store.is_activated()
            && !claim.episode().is_some_and(|episode| {
                row.provider == "claude"
                    && row.channel_id == claim.channel()
                    && row.user_msg_id == episode.user_message_id
                    && row.born_generation == episode.generation
                    && row.turn_nonce.as_deref() == Some(episode.turn_nonce.as_str())
                    && row.hosted_execution_nonce.as_deref() == Some(claim.execution_nonce())
            })
        {
            return Err("native revert effect projection owner changed".into());
        }
        match claim.step() {
            Step::TerminalReceipt => {
                let transcript = if claim.outcome().disposition == Disposition::Executed {
                    let proof = claim_proof(claim)?;
                    let transcript = proof
                        .transcript
                        .ok_or("uncaptured native completion transcript")?;
                    if store.is_activated() && proof.transcript_version.is_none() {
                        return Err("native transcript revision not captured".into());
                    }
                    let session = proof.evidence.ticket.source.map(|source| source.session_id);
                    if store.is_activated() && session.is_none() {
                        return Err("native transcript source not captured".into());
                    }
                    Some((transcript, proof.transcript_version, session))
                } else {
                    None
                };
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
                if let Some((transcript, version, session)) = transcript {
                    let isolated = transcript
                        .persist(self.shared, &row, version.as_ref())
                        .await?;
                    if store.is_activated() {
                        let session = session
                            .as_deref()
                            .ok_or("native transcript source missing")?;
                        let clear_protected =
                            store.settlement().clear_fence().is_some_and(|clear| {
                                clear
                                    .fence()
                                    .episode
                                    .as_ref()
                                    .is_some_and(|episode| &episode.attempt == claim.attempt())
                            });
                        CompletionPayload::restore_metadata(
                            self.shared,
                            &row,
                            session,
                            isolated,
                            clear_protected,
                        )
                        .await?;
                    }
                }
                Ok(Confirm::Done)
            }
            Step::Projection => {
                let provider = row
                    .provider_kind()
                    .ok_or("native projection provider missing")?;
                if !native_projection_identity(&row) {
                    return Err("native projection retirement unconfirmed".into());
                }
                let base = store.runtime_base().to_path_buf();
                let stage = store
                    .is_activated()
                    .then(|| projection_effect(claim, &row))
                    .transpose()?;
                let retirement = store
                    .effect_io(move || {
                        row.retire_native_projection(&base, &provider, stage, |current| {
                            projection_relation(&row, current)
                        })
                    })
                    .await
                    .map_err(|error| error.to_string())??;
                match retirement {
                    NativeProjectionRetirement::Retired => Ok(Confirm::ProjectionRetired),
                    NativeProjectionRetirement::Superseded => Ok(Confirm::ProjectionSuperseded),
                    NativeProjectionRetirement::Unconfirmed => {
                        Err("native projection retirement unconfirmed".into())
                    }
                }
            }
            Step::ReleaseLease => {
                if store.is_activated() {
                    let effect = projection_effect(claim, &row)?;
                    let base = store.runtime_base().to_path_buf();
                    let projected = row.clone();
                    store
                        .effect_io(move || {
                            projected.discard_staged_projection(
                                &base,
                                &ProviderKind::Claude,
                                effect,
                            )
                        })
                        .await
                        .map_err(|error| error.to_string())??;
                }
                let released = self.release(claim, &row).await?;
                if store.is_activated()
                    && claim.outcome().disposition == Disposition::OperatorReleased
                {
                    let pool = self
                        .shared
                        .pg_pool
                        .as_ref()
                        .ok_or("native revert operator release PG unavailable")?;
                    let session =
                        row.session_key
                            .as_deref()
                            .map(str::to_owned)
                            .or_else(|| {
                                row.tmux_session_name.as_deref().map(|session| {
                            crate::services::discord::adk_session::build_namespaced_session_key(
                                &self.shared.token_hash, &ProviderKind::Claude, session,
                            )
                        })
                            })
                            .ok_or("native revert operator release session unavailable")?;
                    let episode = claim.episode().ok_or("native release without a primary")?;
                    crate::db::dispatched_sessions::idle_released_turn_pg(
                        pool,
                        &session,
                        "claude",
                        &episode.turn_nonce,
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                }
                Ok(released)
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
                bot: "claude",
                source: "retained_input_notice",
                reason_code: None,
                session_key: Some(&key),
            },
        )
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
    }

    async fn close_refusal(&self, claim: &EffectClaim) -> Result<(), String> {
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
        let channel = ChannelId::new(claim.channel());
        let ticket = claim.ticket();
        let message = MessageId::new(ticket.input);
        let generation = claim
            .episode()
            .map_or(ticket.generation, |episode| episode.generation);
        turn_view_reconciler::note_intake_turn_cleared_via_shared(
            self.shared,
            channel,
            message,
            generation,
            "native_classifier_refused",
        )
        .await
        .then_some(())
        .ok_or_else(|| "native classifier waiting view not settled".into())
    }

    async fn release(
        &self,
        claim: &EffectClaim,
        row: &InflightTurnState,
    ) -> Result<EffectConfirmation, String> {
        let episode = claim.episode().ok_or("native release without a primary")?;
        use EffectConfirmation::{LeaseReleased, LeaseSuperseded};
        let channel = ChannelId::new(claim.channel());
        let previous = row.born_generation < self.shared.restart.current_generation;
        let (actor, before) = if let Some(work) = self.work {
            let (admission, captured) = work.effect_parts();
            let (key, actor) = admission
                .cleanup
                .as_ref()
                .ok_or("native live lease missing")?;
            if key.channel_id != channel
                || key.user_msg_id != episode.user_message_id
                || key.generation != episode.generation
                || actor.turn_nonce() != Some(episode.turn_nonce.as_str())
                || captured.and_then(|r| r.hosted_execution_nonce.as_deref())
                    != Some(claim.execution_nonce())
            {
                return Err("native lease authority changed".into());
            }
            (Some(actor), work.started_before)
        } else if previous || claim.superseded() {
            (None, std::time::Instant::now())
        } else {
            return Err("native live lease not proved".into());
        };
        let current = match self.shared.mailbox_peek(channel) {
            Some(mailbox) => mailbox
                .try_snapshot()
                .await
                .map_err(|error| format!("native lease mailbox unavailable: {error:?}"))?,
            None => Default::default(),
        };
        let idle = current.active_turn_nonce.is_none() && current.active_user_message_id.is_none();
        let active = match current.cancel_token {
            None if idle && claim.superseded() => return Ok(LeaseSuperseded),
            None if idle && (previous || actor.is_some_and(|a| a.is_completion_cleanup())) => {
                return Ok(LeaseReleased);
            }
            Some(active)
                if current.active_user_message_id.is_some()
                    && current.active_turn_nonce.is_some()
                    && current.active_turn_nonce.as_deref() == active.turn_nonce() =>
            {
                active
            }
            _ => return Err("native lease release unconfirmed".into()),
        };
        if active.turn_nonce() != Some(episode.turn_nonce.as_str()) {
            return Ok(LeaseSuperseded);
        }
        if current.active_user_message_id.map(|id| id.get()) != Some(episode.user_message_id)
            || actor.is_some_and(|actor| !Arc::ptr_eq(actor, &active))
        {
            return Err("native lease authority changed".into());
        }
        let provider = row.provider_kind().ok_or("native lease provider missing")?;
        let result = crate::services::discord::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
            self.shared, &provider, channel, MessageId::new(episode.user_message_id), Some(episode.turn_nonce.clone()),
            before, Some(active),
        ).await;
        let removed = result
            .removed_token
            .ok_or("native lease release rejected")?;
        removed.mark_completion_cleanup();
        crate::services::discord::saturating_decrement_global_active(self.shared);
        if result.persistence_error.is_some() {
            return Err("native lease release persistence unconfirmed".into());
        }
        Ok(LeaseReleased)
    }
}

fn projection_effect(claim: &EffectClaim, row: &InflightTurnState) -> Result<blake3::Hash, String> {
    let scope = serde_json::to_vec(&(
        claim.attempt(),
        claim.execution_nonce(),
        &row.updated_at,
        row.save_generation,
    ))
    .map_err(|error| error.to_string())?;
    Ok(blake3::hash(&scope))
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
        || ticket.key["attempt"]["nonce"].as_str() != Some(claim.attempt().key.as_str())
        || ticket
            .source
            .as_ref()
            .and_then(|source| source.target["execution_nonce"].as_str())
            != Some(claim.execution_nonce())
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
    serde_json::from_value(row.clone()).map_err(|error| error.to_string())
}

fn projection_relation(
    before: &InflightTurnState,
    current: &InflightTurnState,
) -> Option<Ordering> {
    if !native_projection_identity(current)
        || current.provider != before.provider
        || current.channel_id != before.channel_id
        || current.rebind_origin
    {
        return None;
    }
    if current.turn_nonce != before.turn_nonce {
        let order = |row: &InflightTurnState| {
            Some((
                row.born_generation,
                parse_started_at_unix(&row.started_at)?,
                row.user_msg_id,
                row.save_generation,
            ))
        };
        return (order(current)? > order(before)?).then_some(Ordering::Greater);
    }
    (current.session_key == before.session_key
        && current.hosted_execution_nonce == before.hosted_execution_nonce
        && current.hosted_record_id == before.hosted_record_id
        && current.host_locator == before.host_locator
        && current.pending_circuit_evidence.is_empty()
        && (current.restart_mode.is_none()
            || current.drain_before(crate::services::discord::runtime_store::process_generation())))
    .then_some(Ordering::Equal)
}

fn native_projection_identity(row: &InflightTurnState) -> bool {
    row.channel_id != 0
        && row.effective_finalizer_turn_id() != 0
        && row.born_generation != 0
        && row.save_generation != 0
        && !row.started_at.is_empty()
        && !row.updated_at.is_empty()
        && !row.runtime_kind_unknown_on_disk
        && !matches!(row.host_locator, Some(PersistedHostLocator::Unknown(_)))
        && [&row.turn_nonce, &row.hosted_execution_nonce]
            .into_iter()
            .all(|nonce| nonce.as_ref().is_some_and(|value| !value.trim().is_empty()))
}
