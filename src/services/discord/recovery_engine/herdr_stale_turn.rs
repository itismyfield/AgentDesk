//! Recovery of a current hosted turn whose provider finished while its mailbox stayed active.

use std::fs::{File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;

use super::super::herdr_terminate::root_replaced::ChannelTransition;
use super::super::{
    SharedData, herdr_terminate::root_replaced, inflight, native_owners::ChannelOwner,
    turn_finalizer,
};
use super::o_delivery_progress::{self, Proof};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedObservation, HostedRecord, HostedState,
    load_hosted_execution_pg,
};
use crate::domain::human_input::native_source::Episode;
use crate::services::agent_protocol::{NativeTerminalKind, RuntimeHandoffKind};
use crate::services::claude::herdr_turn::{
    EndedTurn, TurnRead, closed_own_turn, ended_turn_read, not_held,
};
use crate::services::claude_tui::activity;
use crate::services::codex_tui::rollout_tail::RolloutRecordDecoder;
use crate::services::provider::cancel_token_claude_interrupt::{
    HerdrSubmission, HerdrTurnStart, herdr_turn,
};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::session_host::herdr_endpoints;
use crate::services::tui_o::shadow::{ShadowProvider, capture::Fingerprint};
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle,
    native_settlement::{Attempt, AttemptId, AttemptPhase},
};
use poise::serenity_prelude::ChannelId;
use std::sync::atomic::Ordering;
use turn_finalizer::{
    FinalizeContext, FinalizeOutcome, SyntheticClaimSnapshot, TerminalEvent, TurnKey,
};

/// Whether the channel's closed hosted turn was released; `None` when its row carries no hosted
/// start evidence, so the turn is not this release's to judge.
pub async fn release_if_idle(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<bool> {
    if let Some(released) = shared.try_closed(provider, channel, None).await {
        return Some(released);
    }
    let row = inflight::load_inflight_state_read_only(provider, channel.get())?;
    row.herdr_turn_start.as_ref()?;
    Some(release(shared, provider, channel, row).await.is_some())
}

fn outside_closed_scope(row: &inflight::InflightTurnState) -> bool {
    row.long_running_placeholder_active
        || row.restart_mode.is_some()
        || row.rebind_origin
        || row.herdr_before_start_stop.is_some()
}

async fn native_held(shared: &SharedData, row: &inflight::InflightTurnState) -> bool {
    shared
        .holds_native_projection(
            &row.provider,
            row.channel_id,
            row.effective_finalizer_turn_id(),
            row.born_generation,
            row.turn_nonce.as_deref(),
        )
        .await
}

async fn bound(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    row: &inflight::InflightTurnState,
) -> Option<HostedObservation> {
    let saved = row.herdr_turn_start.as_ref()?;
    let logical = row.tmux_session_name.as_deref()?;
    let nonce = row
        .turn_nonce
        .as_deref()
        .filter(|nonce| !nonce.is_empty())?;
    let start = &saved.start;
    let generation = shared.restart.current_generation;
    let id = row.effective_finalizer_turn_id();
    let runtime = row.runtime_kind?;
    if row.channel_id != channel.get()
        || row.provider_kind().as_ref() != Some(provider)
        || !matches!(
            (provider, runtime),
            (ProviderKind::Claude, RuntimeHandoffKind::ClaudeTui)
                | (ProviderKind::Codex, RuntimeHandoffKind::CodexTui)
        )
        || row.runtime_kind_unknown_on_disk
        || row.turn_source != inflight::TurnSource::Managed
        || !inflight::row_is_current_generation(row, generation)
        || outside_closed_scope(row)
        || id == 0
        || nonce != saved.turn_nonce
        || row.hosted_execution_nonce.as_deref() != Some(&start.execution_nonce)
        || row.output_path.as_deref().map(std::path::Path::new) != Some(start.source.as_path())
        || !shared
            .restart
            .reconcile_done
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return None;
    }

    let pool = shared.pg_pool.as_ref()?;
    let key = HostedLookupKey::SessionKey(row.session_key.as_deref()?);
    let HostedLookup::Found(observed) = load_hosted_execution_pg(pool, key).await else {
        return None;
    };
    let HostedRecord::Known(execution) = &observed.record else {
        return None;
    };
    let owner = &execution.owner;
    let registry = herdr_endpoints();
    let locator = match row.host_locator.as_ref() {
        Some(inflight::PersistedHostLocator::Known(locator)) => Some(locator),
        Some(inflight::PersistedHostLocator::Unknown(_)) => return None,
        None => None,
    };
    if execution.state != HostedState::Bound
        || row.hosted_record_id != Some(observed.session_id())
        || execution.execution_nonce != start.execution_nonce
        || owner.logical_key != logical
        || owner.channel_id != channel.get().to_string()
        || owner.provider != provider.as_str()
        || owner.discord_token_hash != shared.token_hash
        || !registry.stale_turn_target_matches(execution, locator)
    {
        return None;
    }

    Some(observed)
}

async fn release(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    row: inflight::InflightTurnState,
) -> Option<()> {
    let read_row = || inflight::load_inflight_state_read_only(provider, channel.get());
    let logical = row.tmux_session_name.as_deref()?;
    let nonce = row.turn_nonce.as_deref()?;
    let start = &row.herdr_turn_start.as_ref()?.start;
    let generation = shared.restart.current_generation;
    let id = row.effective_finalizer_turn_id();
    let runtime = row.runtime_kind?;
    let _transition = shared
        .session_transition_locks
        .lock(channel)
        .try_lock_owned()
        .ok()?;
    let mailbox = shared.mailbox_peek(channel)?;
    let active = mailbox.try_snapshot().await.ok()?;
    let actor = active.cancel_token?;
    if active.active_user_message_id.map(|message| message.get()) != Some(id)
        || active.active_turn_nonce.as_deref() != Some(nonce)
        || active.clear_takes_injection_reservation
        || shared
            .tmux_watchers
            .channel_binding(&channel)
            .is_some_and(|binding| binding.tmux_session_name != logical)
        || inflight::before_start_receipt_present(provider, channel.get())
        || native_held(shared, &row).await
    {
        return None;
    }

    let observed = bound(shared, provider, channel, &row).await?;
    let HostedRecord::Known(execution) = &observed.record else {
        return None;
    };
    let pool = shared.pg_pool.as_ref()?;
    let registry = herdr_endpoints();
    let stamp = |meta: &Metadata| (meta.dev(), meta.ino(), meta.len(), meta.modified().ok());
    let (source, execution) = (start.clone(), execution.clone());
    let end = tokio::task::spawn_blocking(move || {
        let mut file = File::open(&source.source).ok()?;
        let before = file.metadata().ok()?;
        if (before.dev(), before.ino()) != source.file? || before.len() < source.offset {
            return None;
        }
        let (end, has_output) = match runtime {
            RuntimeHandoffKind::ClaudeTui => {
                let (terminal, end) =
                    closed_own_turn(&mut file, source.submitted_at?, source.offset, before.len())?;
                if terminal.kind != NativeTerminalKind::Completed {
                    return None;
                }
                (
                    end,
                    !terminal.result.trim().is_empty() || !terminal.output.is_empty(),
                )
            }
            RuntimeHandoffKind::CodexTui => {
                RolloutRecordDecoder::closed_own_herdr_turn(&mut file, source.offset, before.len())?
            }
            _ => return None,
        };
        not_held(&source.execution_nonce).ok()?;
        Some((end, has_output, stamp(&before)))
    })
    .await
    .ok()
    .flatten()?;
    let (end, has_output, before) = end;
    let empty = !has_output && row.full_response.trim().is_empty() && row.last_offset <= before.2;
    if !row.terminal_delivery_committed && !row.silent_turn && !empty {
        if super::super::turn_bridge::before_start_stop::o_owns_body(&row) != Some(true)
            || super::o_delivery_progress::o_delivered_through(channel, &start.source, end)
                .await
                .is_err()
        {
            return None;
        }
    }

    root_replaced::current(pool, &observed).await.ok()?;
    if !tokio::task::spawn_blocking(move || registry.verify_stale_turn_execution(&execution))
        .await
        .ok()?
        || stamp(&std::fs::metadata(&start.source).ok()?) != before
        || read_row().is_none_or(|fresh| {
            fresh.turn_nonce != row.turn_nonce || fresh.save_generation != row.save_generation
        })
    {
        return None;
    }
    let mut snapshot = SyntheticClaimSnapshot::for_completed_input(&row);
    snapshot.recovery_actor = Some(Arc::downgrade(&actor));
    let key = TurnKey::new(channel, id, generation).with_episode_nonce(Some(nonce));
    let context = FinalizeContext {
        allow_completion_cleanup: true,
        ..FinalizeContext::stale_busy_mailbox()
    };
    let outcome = shared
        .turn_finalizer
        .submit_terminal_with_claim_snapshot(
            key,
            provider.clone(),
            TerminalEvent::Complete,
            context,
            Some(snapshot),
            shared.clone(),
        )
        .await;
    match outcome {
        FinalizeOutcome::Finalized {
            removed_token: Some(removed),
            ..
        } if Arc::ptr_eq(&actor, &removed) => Some(()),
        _ => None,
    }
}

type QueueFront = Option<(Option<String>, u64, u64)>;
type ApplyPin = Box<dyn FnOnce() -> Result<Box<dyn Send>, String> + Send>;

pub struct ClosedEpisodeProof {
    observed: HostedObservation,
    mailbox: ChannelMailboxHandle,
    actor: Arc<CancelToken>,
    front: QueueFront,
    owner: Arc<ChannelOwner>,
    attempt: AttemptId,
    revision: u64,
    row: inflight::InflightTurnState,
    range: [u64; 2],
    apply: ApplyPin,
}

fn episode_of(input: &Attempt) -> Option<&Episode> {
    input.attribution.as_ref()?.owning_episode.as_ref()
}

async fn queue_front(mailbox: &ChannelMailboxHandle) -> Option<QueueFront> {
    mailbox
        .v2_request(|slot| {
            slot.as_ref()
                .map_or(Ok(None), |owner| owner.episode_front())
        })
        .await
        .ok()
}

fn submitted(
    actor: &CancelToken,
    logical: &str,
    nonce: &str,
    start: &HerdrTurnStart,
) -> Option<bool> {
    let state = actor.herdr_interrupt_state()?;
    (actor.turn_nonce() == Some(nonce)
        && actor.restart_mode().is_none()
        && state.turn_start.get() == Some(start)
        && herdr_turn(logical, nonce).is_some_and(|turn| Arc::ptr_eq(&turn, &state))
        && state.submission.try_lock().is_ok_and(|input| {
            input.submission == HerdrSubmission::Submitted
                && input.execution.as_ref() == Some(&start.execution_nonce)
        }))
    .then(|| {
        !actor.cancelled.load(Ordering::Acquire)
            && !state.user_stop.load(Ordering::Acquire)
            && state.stop_sent.get().is_none()
    })
}

impl SharedData {
    pub async fn collect_closed_episode_proof(
        self: &Arc<Self>,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> Result<Option<ClosedEpisodeProof>, String> {
        if *provider != ProviderKind::Claude {
            return Ok(None);
        }
        if let Some(row) = inflight::load_inflight_state_read_only_result(provider, channel.get())?
        {
            if row.tui_terminal_kind == Some(NativeTerminalKind::Aborted) {
                return Ok(None);
            }
            if row.herdr_turn_start.is_some() && native_held(self, &row).await {
                if outside_closed_scope(&row) {
                    return Ok(None);
                }
                return collect(self, channel, row)
                    .await
                    .ok_or_else(|| "closed episode unproved".into());
            }
        }
        if let Some(mailbox) = self.mailbox_peek(channel) {
            let active = mailbox
                .try_snapshot()
                .await
                .map_err(|_| "mailbox unavailable")?;
            if let Some(actor) = active.cancel_token
                && actor
                    .herdr_interrupt_state()
                    .is_some_and(|state| state.turn_start.get().is_some())
            {
                let key = TurnKey::new(
                    channel,
                    active
                        .active_user_message_id
                        .ok_or("actor message missing")?
                        .get(),
                    self.restart.current_generation,
                )
                .with_episode_nonce(active.active_turn_nonce.as_deref());
                if self.native_episode(key).await? == Some(true) {
                    return Err("native episode start projection unavailable".into());
                }
            }
        }
        Ok(None)
    }
}

async fn collect(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    row: inflight::InflightTurnState,
) -> Option<Option<ClosedEpisodeProof>> {
    use super::o_delivery_progress::{ODeliveryError, o_delivered_through_file};
    use crate::services::tui_prompt_dedupe::binding_events::subscribe_binding_events;
    let provider = &ProviderKind::Claude;
    let binding = subscribe_binding_events(channel.get()).ok()?;
    let seq = *binding.borrow();
    let message = row.user_msg_id;
    if message == 0
        || message != row.effective_finalizer_turn_id()
        || inflight::before_start_receipt_present(provider, channel.get())
    {
        return None;
    }
    let saved = row.herdr_turn_start.as_ref()?;
    let start = saved.start.clone();
    let nonce = saved.turn_nonce.clone();
    let logical = row.tmux_session_name.clone()?;
    let file = start.file?;
    let observed = bound(shared, provider, channel, &row).await?;
    let HostedRecord::Known(execution) = &observed.record else {
        return None;
    };
    let mailbox = shared.mailbox_peek(channel)?;
    let active = mailbox.try_snapshot().await.ok()?;
    let actor = active.cancel_token?;
    if active.active_user_message_id?.get() != message
        || active.active_turn_nonce.as_ref() != Some(&nonce)
        || active.clear_takes_injection_reservation
        || actor.herdr_interrupt_state()?.owner != execution.owner
        || shared
            .tmux_watchers
            .channel_binding(&channel)
            .is_some_and(|b| b.tmux_session_name != logical)
    {
        return None;
    }
    let close_allowed = submitted(&actor, &logical, &nonce, &start)?;
    let front = queue_front(&mailbox).await?;
    let owners = shared.restart.native_channel_owners.get()?;
    let owner = owners.existing(channel.get()).await.ok()??;
    let (attempt, ticket, revision, contested) = {
        let store = owner.lock().await;
        let mut matching = store.settlement().attempts().filter(|(_, input)| {
            episode_of(input).is_some_and(|episode| {
                episode.user_message_id == message
                    && episode.generation == row.born_generation
                    && episode.turn_nonce.as_str() == nonce
            })
        });
        let (attempt, input) = matching.next()?;
        if matching.next().is_some()
            || !matches!(
                input.phase,
                AttemptPhase::Keyed { .. } | AttemptPhase::Receipted { .. }
            )
        {
            return None;
        }
        let ticket = store.native_ticket(attempt)?;
        let source = ticket.source.as_ref()?;
        let contested = store.settlement().attempts().any(|(id, other)| {
            id != attempt
                && episode_of(other).is_some()
                && !matches!(other.phase, AttemptPhase::NotSent { .. })
                && store
                    .native_ticket(id)
                    .and_then(|ticket| ticket.source)
                    .map_or(other.phase.unresolved(), |held| {
                        held.file == source.file
                            && held.transcript == source.transcript
                            && (other.phase.unresolved() || held.offset >= start.offset)
                    })
        });
        (
            attempt.clone(),
            ticket,
            store.settlement().revision(),
            contested,
        )
    };
    let source = ticket.source.as_ref()?;
    let at = execution.location.as_ref()?;
    source.validate(&ticket.key).ok()?;
    if contested
        || attempt.namespace.strip_prefix("claude/") != Some(shared.token_hash.as_str())
        || source.target["owner"] != logical
        || source.target["root"] != at.socket_addr
        || source.target["execution_nonce"] != start.execution_nonce
        || at.host != "herdr"
        || source.file != [file.0, file.1]
        || source.transcript != start.source
        || row.session_id.as_ref() != Some(&source.session_id)
    {
        return None;
    }
    let fingerprint = |path: &std::path::Path| Fingerprint::of(&std::fs::metadata(path).ok()?).ok();
    let stamp = fingerprint(&start.source)?;
    let (read, session, end) = (start.clone(), source.session_id.clone(), stamp.len);
    let (opener, closed) = tokio::task::spawn_blocking(move || {
        crate::services::tui_o::writer::input_facts::native::closed_episode(
            &read.source,
            &session,
            file,
            read.offset,
            end,
            read.submitted_at?,
        )
    })
    .await
    .ok()??;
    if opener < source.offset {
        return None;
    }
    if !closed {
        let current = owner.lock().await.settlement().revision();
        return (current == revision
            && *binding.borrow() == seq
            && fingerprint(&start.source)? == stamp)
            .then_some(None);
    }
    if !close_allowed
        || row
            .terminal_receipt
            .is_some_and(|stamp| stamp.outcome != crate::db::turns::TerminalOutcome::Completed)
    {
        return None;
    }
    match o_delivered_through_file(channel, &start.source, file, end).await {
        Ok(()) => (),
        Err(ODeliveryError::Unknown(_)) => return None,
        Err(ODeliveryError::Pending(_)) => {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
            if !shared
                .o_range_receipts_delivered(channel, &start.source, file, (opener, end), deadline)
                .await?
            {
                return None;
            }
        }
    }
    let target = herdr_endpoints().target_with_evidence(execution, Default::default())?;
    let execution = execution.clone();
    let idle = tokio::task::spawn_blocking(move || {
        target
            .closed_episode_process_idle(&execution)
            .then(|| activity::observe(&execution.owner.logical_key))
    })
    .await
    .ok()??;
    if !idle.idle_for_episode(channel.get(), &start.execution_nonce, &start.source, file)
        || !idle.current()
        || fingerprint(&start.source)? != stamp
    {
        return None;
    }
    let runtime = shared.clone();
    let expected = mailbox.clone();
    let token = actor.clone();
    let captured = row.clone();
    let apply = Box::new(move || {
        let provider = &ProviderKind::Claude;
        let (pin, current) = runtime.try_pin_native_row(channel.get())?;
        if current.save_generation != row.save_generation
            || current.updated_at != row.updated_at
            || current.output_path != row.output_path
            || current.session_id != row.session_id
            || current.tmux_session_name != row.tmux_session_name
            || current.runtime_kind != row.runtime_kind
            || current.runtime_kind_unknown_on_disk
            || current.provider != row.provider
            || current.turn_source != row.turn_source
            || current.effective_finalizer_turn_id() != message
            || current.rebind_origin
            || current.long_running_placeholder_active
            || current.restart_mode.is_some()
            || current.herdr_before_start_stop.is_some()
            || current.terminal_receipt != row.terminal_receipt
            || current.channel_id != row.channel_id
            || current.turn_nonce != row.turn_nonce
            || current.user_msg_id != message
            || current.born_generation != row.born_generation
            || current.session_key != row.session_key
            || current.hosted_record_id != row.hosted_record_id
            || current.hosted_execution_nonce != row.hosted_execution_nonce
            || current.herdr_turn_start.as_ref().is_none_or(|saved| {
                saved.start != start || Some(&saved.turn_nonce) != row.turn_nonce.as_ref()
            })
            || current.tui_terminal_kind != row.tui_terminal_kind
            || !runtime
                .mailbox_peek(channel)
                .is_some_and(|handle| handle.same_actor(&expected))
            || submitted(
                &token,
                &logical,
                row.turn_nonce.as_deref().ok_or("turn nonce missing")?,
                &start,
            ) != Some(true)
            || inflight::before_start_receipt_present(provider, channel.get())
            || !idle.try_current()
            || fingerprint(&start.source) != Some(stamp)
        {
            return Err("closed episode changed before release".to_string());
        }
        not_held(&start.execution_nonce)?;
        if *binding.borrow() != seq {
            return Err("closed episode binding changed".into());
        }
        Ok(Box::new(pin) as Box<dyn Send>)
    });
    Some(Some(ClosedEpisodeProof {
        observed,
        mailbox,
        actor,
        front,
        owner,
        attempt,
        revision,
        row: captured,
        range: [opener, end],
        apply,
    }))
}

impl ClosedEpisodeProof {
    pub async fn commit_under_transition(
        self,
        shared: &Arc<SharedData>,
        lease: &ChannelTransition<'_>,
    ) -> bool {
        let Some(pool) = shared.pg_pool.as_ref() else {
            return false;
        };
        let channel = ChannelId::new(self.row.channel_id);
        if !lease.matches(shared.as_ref(), channel)
            || root_replaced::current(pool, &self.observed).await.is_err()
            || queue_front(&self.mailbox).await != Some(self.front)
            || !self.mailbox.try_snapshot().await.is_ok_and(|active| {
                active.pending_user_dispatch.is_none()
                    && !active.clear_takes_injection_reservation
                    && active
                        .cancel_token
                        .is_some_and(|actor| Arc::ptr_eq(&actor, &self.actor))
            })
        {
            return false;
        }
        turn_finalizer::native_control::release_closed(
            shared,
            (&self.owner, &self.attempt, self.revision),
            &self.row,
            self.range,
            self.apply,
        )
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(channel_id = channel.get(), %error, "closed episode release deferred");
            false
        })
    }
}

impl SharedData {
    pub(in crate::services::discord) async fn try_closed(
        self: &Arc<Self>,
        provider: &ProviderKind,
        channel: ChannelId,
        expected: Option<&Arc<CancelToken>>,
    ) -> Option<bool> {
        let proof = match self.collect_closed_episode_proof(provider, channel).await {
            Ok(Some(proof)) => proof,
            Err(_) => return Some(false),
            Ok(None) => return None,
        };
        if expected.is_some_and(|expected| !Arc::ptr_eq(expected, &proof.actor)) {
            return Some(false);
        }
        let Ok(lease) = ChannelTransition::try_acquire(self.as_ref(), channel) else {
            return Some(false);
        };
        Some(proof.commit_under_transition(self, &lease).await)
    }
}

pub(super) fn read_ended_turn(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel: u64,
    logical: Option<&str>,
    start: &HerdrTurnStart,
    actor: &Arc<CancelToken>,
    end_id: String,
) -> Option<Proof> {
    let mut file = File::open(&start.source).ok()?;
    let stamp = Fingerprint::of(&file.metadata().ok()?).ok()?;
    if start.file != Some((stamp.dev, stamp.ino)) || stamp.len < start.offset {
        return None;
    }
    let (shadow, native) = match provider {
        ProviderKind::Claude => (
            ShadowProvider::Claude,
            match ended_turn_read(&mut file, start.submitted_at?, stamp.len).ok()? {
                TurnRead::Terminal(_) => Err(Proof::Terminal),
                TurnRead::Mixed { after_prompt } if after_prompt || logical.is_none() => {
                    Err(Proof::Mixed)
                }
                TurnRead::Mixed { .. } => Ok(Some(start.offset)),
                TurnRead::NoTerminal => Ok(None),
            },
        ),
        ProviderKind::Codex => (
            ShadowProvider::Codex,
            match RolloutRecordDecoder::replay_ended_herdr_turn(
                &mut file,
                start.offset,
                stamp.len,
                actor,
            )? {
                EndedTurn::Terminal => Err(Proof::Terminal),
                EndedTurn::Mixed => Err(Proof::Mixed),
                EndedTurn::NoTerminal => Ok(None),
            },
        ),
        _ => return None,
    };
    if Fingerprint::of(&file.metadata().ok()?).ok()? != stamp {
        return None;
    }
    let assistant_only_from = match native {
        Ok(offset) => offset,
        Err(proof) => return Some(proof),
    };
    o_delivery_progress::read(
        root,
        channel,
        logical,
        (shadow, &start.execution_nonce),
        (&start.source, start.offset),
        stamp,
        (end_id, assistant_only_from),
    )
}
