use super::{Arc, CancelToken, SharedData};
use crate::domain::human_input::native_source::{Execution, Ticket};
use crate::domain::ids::ChannelId;
use crate::services::chat::native_owners::ChannelOwner;
use crate::services::tui_o::writer::{
    input_facts::native::{Idle, Observation},
    input_notices::NoticeOrigin,
};
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, ChannelStore, Command, Control, Disposition, EffectCapture,
    EffectClaim, EffectConfirmation, EffectReason, NativeControlResult, OriginalGroup,
};

pub(super) fn active_hosted(
    state: &ChannelStore,
    provider: &str,
    keyed: bool,
    receipted: bool,
) -> Vec<(AttemptId, Ticket)> {
    let settlement = state.settlement();
    settlement
        .attempts()
        .filter_map(|(id, input)| {
            let running = match input.phase {
                AttemptPhase::Keyed { .. } => keyed,
                AttemptPhase::Receipted { .. } => receipted,
                _ => false,
            };
            (running && !settlement.native_control_ends(id)).then_some(())?;
            let attr = input.attribution.as_ref()?;
            attr.owning_episode.as_ref()?;
            let attempt = &attr.key.attempt;
            (attempt.provider == provider
                && matches!(attempt.target.execution(), Some(Execution::Hosted(_))))
            .then_some(())?;
            Some((id.clone(), state.native_ticket(id)?))
        })
        .collect()
}

pub(super) async fn idle_attempt(
    owner: &ChannelOwner,
    provider: &str,
    mailbox: &ChannelMailboxHandle,
    token: &Arc<CancelToken>,
) -> Option<(AttemptId, Ticket)> {
    let nonce = token.turn_nonce()?;
    let current = mailbox.try_snapshot().await.ok()?;
    let message = current.active_user_message_id?.get();
    if !Arc::ptr_eq(current.cancel_token.as_ref()?, token)
        || current.active_turn_nonce.as_deref() != Some(nonce)
    {
        return None;
    }
    let active = active_hosted(&*owner.lock().await, provider, true, true);
    let mut matching = active.into_iter().filter(|(_, ticket)| {
        ticket.owning_episode.as_ref().is_some_and(|episode| {
            episode.turn_nonce == nonce && episode.user_message_id == message
        })
    });
    let attempt = matching.next()?;
    matching.next().is_none().then_some(attempt)
}

pub(super) enum IdleProof {
    Observed(Idle),
    ClaudeStop(u64),
}

fn ended_codex(
    submitted: &crate::services::provider::cancel_token_claude_interrupt::HostedTurnStart,
    start: u64,
    turn: &str,
) -> bool {
    submitted
        .codex_own_turn()
        .is_ok_and(|own| own.started_at == start && own.turn_id == turn)
}

pub(super) async fn ended_hosted(
    owner: &ChannelOwner,
    mailbox: Option<ChannelMailboxHandle>,
    hash: &str,
    origin: &NoticeOrigin,
    current: &Observation,
    idle: Option<IdleProof>,
) -> Option<AttemptId> {
    use crate::services::provider::cancel_token_claude_interrupt::HostedSubmission;
    let (provider, start, turn) = match idle? {
        IdleProof::Observed(Idle::Source) => return None,
        IdleProof::Observed(Idle::Codex { start, turn }) => ("codex", start, Some(turn)),
        IdleProof::ClaudeStop(start) => ("claude", start, None),
    };
    let mailbox = mailbox?;
    let token = mailbox.cancel_token().await.ok()??;
    let state = token.hosted_interrupt_state()?;
    let submitted = state.turn_start.get()?.clone();
    let source = &origin.record.source;
    let (submission, execution) = state
        .submission
        .try_lock()
        .ok()
        .map(|i| (i.submission, i.execution.clone()))?;
    let file = (source.dev, source.ino);
    if submission != HostedSubmission::Submitted
        || execution
            .as_deref()
            .is_some_and(|n| n != submitted.execution_nonce)
        || state.owner.provider != provider
        || state.owner.discord_token_hash != hash
        || state.owner.logical_key != origin.logical_session
        || submitted.execution_nonce != origin.execution_nonce
        || submitted.source != source.path
        || submitted.file.is_some_and(|f| f != file)
    {
        return None;
    }
    if let Some(turn) = &turn {
        if state.seen_turn_id().is_some_and(|id| id != *turn) {
            return None;
        }
    } else if !state.user_stop.load(std::sync::atomic::Ordering::Acquire)
        || execution.is_none()
        || submitted.file.is_none()
        || submitted.offset > start
    {
        return None;
    }
    let (id, ticket) = idle_attempt(owner, provider, &mailbox, &token).await?;
    let registered = ticket.source.as_ref()?;
    if state.owner.channel_id != ticket.channel_id.to_string()
        || ticket.key.execution_nonce()? != submitted.execution_nonce
        || ticket.key.owner()? != origin.logical_session
        || !ticket.matches_binding(&current.binding, &current.devices)
        || registered.offset > start
    {
        return None;
    }
    let through = origin.record.end;
    tokio::task::spawn_blocking(move || {
        if let Some(turn) = &turn
            && !ended_codex(&submitted, start, turn)
        {
            return None;
        }
        let meta = std::fs::metadata(&submitted.source).ok()?;
        (meta.len() == through
            && (provider == "codex"
                || crate::services::tui_o::shadow::capture::file_identity(&meta) == file))
            .then_some(id)
    })
    .await
    .ok()?
}

pub(super) enum Cancellation {
    Discard,
    Recovered,
    Ended,
    Switched,
    Unconfirmed,
}

impl ChannelOwner {
    pub async fn cancel_owned(&self, id: &AttemptId) -> Result<(), String> {
        settle_unreceived(&mut *self.lock().await, id, Some(Cancellation::Discard)).await
    }
}

pub(super) async fn settle_unreceived(
    state: &mut ChannelStore,
    id: &AttemptId,
    cancel: Option<Cancellation>,
) -> Result<(), String> {
    let input = state
        .settlement()
        .attempt(id)
        .ok_or("native control attempt missing")?;
    if !input.phase.unresolved() {
        return Ok(());
    }
    let keyed = cancel.is_some();
    let attr = input.attribution.as_ref().filter(|_| keyed);
    let stopped = || {
        matches!(
            state.settlement().native_control_result(id),
            Some(NativeControlResult::InterruptAccepted | NativeControlResult::Ended)
        )
    };
    let unanswered = match cancel {
        None | Some(Cancellation::Discard | Cancellation::Unconfirmed) => false,
        Some(Cancellation::Switched) => true,
        Some(Cancellation::Recovered | Cancellation::Ended) => attr.is_some_and(|a| {
            if a.owning_episode.is_some() {
                return a.can_offer_resend() && stopped();
            }
            !matches!(cancel, Some(Cancellation::Recovered))
                || input.phase.source().is_some()
                || state.restart_keyed(id).is_none()
        }),
    };
    let origins = attr
        .and_then(|attribution| attribution.owning_episode.as_ref())
        .and_then(|episode| episode.extra.get("execution"))
        .map(|context| serde_json::from_value(context["input_origin_ids"].clone()))
        .transpose()
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let capture = EffectCapture {
        joined: Vec::new(),
        row: None,
        proof: None,
        origins,
        confirmed_at: chrono::Utc::now(),
        reason: if matches!(cancel, Some(Cancellation::Unconfirmed)) {
            EffectReason::Unconfirmed
        } else if unanswered {
            EffectReason::Unanswered
        } else {
            EffectReason::Outcome
        },
    };
    let command = if keyed {
        Command::CommitControl(Control::Cancelled { row: None })
    } else {
        Command::CommitAbstain { source_idle: true }
    };
    state
        .publish_effect(id.clone(), command, capture)
        .await
        .map_err(|error| format!("{error:?}"))
}

pub(super) async fn release_lease(
    shared: &std::sync::Arc<SharedData>,
    claim: &EffectClaim,
    original: &OriginalGroup,
    ended: bool,
    pending_notice: bool,
) -> Result<EffectConfirmation, String> {
    let episode = claim.episode().ok_or("native release without a primary")?;
    use EffectConfirmation::{LeaseReleased, LeaseSuperseded};
    let channel = ChannelId::new(claim.channel());
    let previous = episode.generation < shared.restart.current_generation;
    let persistence = shared.queue_persistence_context(&shared.provider);
    let mailbox = shared.mailbox_peek(channel);
    let current = match mailbox.as_ref() {
        Some(mailbox) => mailbox
            .try_snapshot()
            .await
            .map_err(|error| format!("native lease mailbox unavailable: {error:?}"))?,
        None => Default::default(),
    };
    let idle = current.active_turn_nonce.is_none() && current.active_user_message_id.is_none();
    let active = match current.cancel_token {
        None if idle && (ended || claim.superseded()) => return Ok(LeaseSuperseded),
        None if idle && previous => return Ok(LeaseReleased),
        None if idle => {
            let mailbox = mailbox.unwrap_or_else(|| shared.mailbox(channel));
            mailbox.v2_ensure_channel(&persistence, channel).await?;
            let (key, originals) = original.clone();
            let namespace = claim.attempt().namespace.clone();
            return mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .ok_or("native lease release queue not adopted")?
                        .confirms_native_release(&namespace, &key, &originals)?
                        .then_some(LeaseReleased)
                        .ok_or_else(|| "native lease release unconfirmed".into())
                })
                .await;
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
    if current.active_user_message_id.map(|id| id.get()) != Some(episode.user_message_id) {
        return Err("native lease authority changed".into());
    }
    let mailbox = mailbox.ok_or("native lease mailbox unavailable")?;
    let result = mailbox
        .finish_native_primary(
            claim.clone(),
            original.clone(),
            pending_notice,
            active,
            std::time::Instant::now(),
            persistence,
        )
        .await
        .ok_or("native lease release claim missing episode")?;
    if let Some(error) = result.persistence_error {
        return Err(error);
    }
    let removed = result
        .removed_token
        .ok_or("native lease release rejected")?;
    mailbox.recovery_done().mark_done();
    if claim.outcome().disposition != Disposition::OperatorReleased {
        removed.mark_completion_cleanup();
    }
    crate::services::chat::saturating_decrement_global_active(shared);
    Ok(LeaseReleased)
}
