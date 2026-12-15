//! Recovery of a current hosted turn whose provider finished while its mailbox stayed active.

use std::fs::{File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;

use super::super::session_transition::SessionTransitionLease;
use super::super::{SharedData, herdr_terminate::root_replaced, inflight, turn_finalizer};
use super::o_delivery_progress::{self, Proof};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedObservation, HostedRecord, HostedState,
    load_hosted_execution_pg,
};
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
use crate::services::turn_orchestrator::{ChannelMailboxHandle, ReleaseCommit};
use poise::serenity_prelude::ChannelId;
use std::sync::atomic::Ordering;
use std::time::Instant;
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
    if let Some(released) = try_closed(shared, provider, channel, None).await {
        return Some(released);
    }
    let row = inflight::load_inflight_state_read_only(provider, channel.get())?;
    row.herdr_turn_start.as_ref()?;
    Some(release(shared, provider, channel, row).await.is_some())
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
        || row.long_running_placeholder_active
        || row.restart_mode.is_some()
        || row.rebind_origin
        || row.herdr_before_start_stop.is_some()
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
        || turn_finalizer::native_prepare::holds_row(shared, &row).await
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

pub struct ClosedEpisodeProof {
    channel: ChannelId,
    mailbox: ChannelMailboxHandle,
    observed: HostedObservation,
    actor: Arc<CancelToken>,
    nonce: String,
    message: u64,
    before: Instant,
    commit: ReleaseCommit,
}

fn submitted(actor: &CancelToken, logical: &str, nonce: &str, start: &HerdrTurnStart) -> bool {
    let Some(state) = actor.herdr_interrupt_state() else {
        return false;
    };
    actor.turn_nonce() == Some(nonce)
        && actor.restart_mode().is_none()
        && !actor.cancelled.load(Ordering::Acquire)
        && !state.user_stop.load(Ordering::Acquire)
        && state.stop_sent.get().is_none()
        && state.turn_start.get() == Some(start)
        && herdr_turn(logical, nonce).is_some_and(|turn| Arc::ptr_eq(&turn, &state))
        && state.submission.try_lock().is_ok_and(|input| {
            input.submission == HerdrSubmission::Submitted
                && input.execution.as_ref() == Some(&start.execution_nonce)
        })
}

pub async fn collect_closed_episode_proof(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Option<ClosedEpisodeProof>, String> {
    if *provider != ProviderKind::Claude {
        return Ok(None);
    }
    if let Some(row) = inflight::load_inflight_state_read_only_result(provider, channel.get())? {
        if row.tui_terminal_kind == Some(NativeTerminalKind::Aborted) {
            return Ok(None);
        }
        if row.herdr_turn_start.is_some()
            && turn_finalizer::native_prepare::holds_row(shared, &row).await
        {
            return collect(shared, channel, row)
                .await
                .map(Some)
                .ok_or_else(|| "closed episode unproved".into());
        }
    }
    if let Some(mailbox) = shared.mailbox_peek(channel) {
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
                shared.restart.current_generation,
            )
            .with_episode_nonce(active.active_turn_nonce.as_deref());
            if shared.turn_finalizer.native_scope(key, &actor).await? {
                return Err("native episode start projection unavailable".into());
            }
        }
    }
    Ok(None)
}

async fn collect(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    mut row: inflight::InflightTurnState,
) -> Option<ClosedEpisodeProof> {
    use super::o_delivery_progress::{ODeliveryError, o_delivered_through_file};
    use crate::services::tui_prompt_dedupe::binding_events::subscribe_binding_events;
    let before = Instant::now();
    let provider = &ProviderKind::Claude;
    let binding = subscribe_binding_events(channel.get()).ok()?;
    let seq = *binding.borrow();
    let message = row.user_msg_id;
    if message == 0
        || message != row.effective_finalizer_turn_id()
        || row
            .terminal_receipt
            .is_some_and(|stamp| stamp.outcome != crate::db::turns::TerminalOutcome::Completed)
        || !matches!(
            row.tui_terminal_kind,
            None | Some(NativeTerminalKind::Completed)
        )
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
        || !submitted(&actor, &logical, &nonce, &start)
        || shared
            .tmux_watchers
            .channel_binding(&channel)
            .is_some_and(|b| b.tmux_session_name != logical)
    {
        return None;
    }
    let front = if active.v2_queue.is_some() {
        mailbox
            .v2_request(|slot| {
                slot.as_ref()
                    .ok_or("queue owner disappeared")?
                    .episode_front()
            })
            .await
            .ok()?
    } else {
        active
            .intervention_queue
            .first()
            .map(|item| (None, item.message_id.get(), item.queued_generation))
    };
    let key = TurnKey::new(channel, message, row.born_generation).with_episode_nonce(Some(&nonce));
    let (history, namespace, ticket) =
        turn_finalizer::native_prepare::closed_input(shared, key, &actor).await?;
    let source = ticket.source.as_ref()?;
    let at = execution.location.as_ref()?;
    source.validate(&ticket.key).ok()?;
    if namespace.strip_prefix("claude/") != Some(shared.token_hash.as_str())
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
    let view = history
        .native_classification_for_channel(channel.get())
        .ok()?;
    let revision = view.revision;
    if !view
        .registrations
        .iter()
        .any(|r| r.namespace == namespace && r.ticket == ticket && !r.not_sent)
        || view.registrations.iter().any(|r| {
            !r.not_sent
                && r.ticket.owning_episode.is_some()
                && (r.namespace != namespace || r.ticket != ticket)
                && r.ticket.source.as_ref().map_or(r.candidate, |other| {
                    other.file == source.file
                        && other.transcript == source.transcript
                        && (r.candidate || r.barrier.is_some() || other.offset >= start.offset)
                })
        })
    {
        return None;
    }
    let fingerprint = |path: &std::path::Path| Fingerprint::of(&std::fs::metadata(path).ok()?).ok();
    let stamp = fingerprint(&start.source)?;
    let (read, session, end) = (start.clone(), source.session_id.clone(), stamp.len);
    let opener = tokio::task::spawn_blocking(move || {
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
    match o_delivered_through_file(channel, &start.source, file, end).await {
        Ok(()) => (),
        Err(ODeliveryError::Unknown(_)) => return None,
        Err(ODeliveryError::Pending(_)) => {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
            if !super::super::outbound::o_delivery_evidence::o_range_receipts_delivered(
                shared,
                channel,
                &start.source,
                file,
                (opener, end),
                deadline,
            )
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
            .idle_cleanup_proven(&execution, 0)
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
    let input = serde_json::to_string(&(&namespace, &ticket.key)).ok()?;
    let runtime = shared.clone();
    let expected = mailbox.clone();
    let token = actor.clone();
    row.user_text.clear();
    row.full_response.clear();
    let proof = serde_json::json!({"row":row,"file":file,"start":opener,"end":end});
    let apply = Box::new(move || {
        let provider = &ProviderKind::Claude;
        let path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().ok_or("missing runtime")?,
            provider,
            channel.get(),
        );
        let _pin = inflight::try_lock_inflight_state_path(&path)?;
        let current = inflight::load_inflight_state_read_only_result(provider, channel.get())?
            .ok_or("inflight row missing")?;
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
            || runtime.restart.current_generation != current.born_generation
            || !runtime
                .mailbox_peek(channel)
                .is_some_and(|handle| handle.same_actor(&expected))
            || !submitted(
                &token,
                &logical,
                row.turn_nonce.as_deref().ok_or("turn nonce missing")?,
                &start,
            )
            || inflight::before_start_receipt_present(provider, channel.get())
            || !idle.try_current()
            || fingerprint(&start.source) != Some(stamp)
        {
            return Err("closed episode changed before release".to_string());
        }
        not_held(&start.execution_nonce)?;
        let pinned = binding.borrow();
        if *pinned != seq {
            return Err("closed episode binding changed".into());
        }
        history.try_prove_closed_episode(&namespace, &ticket, &proof, revision)
    });
    let (state, finished) = (shared.clone(), actor.clone());
    let released = Box::new(move || {
        finished.mark_completion_cleanup();
        super::super::saturating_decrement_global_active(&state);
    });
    let commit = ReleaseCommit::VerifiedClosedEpisode {
        input,
        front,
        apply,
        released,
    };
    Some(ClosedEpisodeProof {
        channel,
        mailbox,
        observed,
        actor,
        nonce,
        message,
        before,
        commit,
    })
}

pub async fn commit_closed_episode_under_transition(
    shared: &Arc<SharedData>,
    lease: &SessionTransitionLease<'_, SharedData>,
    proof: ClosedEpisodeProof,
) -> bool {
    let ClosedEpisodeProof {
        channel,
        mailbox,
        observed,
        actor,
        nonce,
        message,
        before,
        commit,
    } = proof;
    let Some(pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    if !lease.matches(shared.as_ref(), channel)
        || root_replaced::current(pool, &observed).await.is_err()
    {
        return false;
    }
    let persistence =
        super::super::queue_persistence_context(shared, &ProviderKind::Claude, channel);
    let result = mailbox
        .release_turn_lease_if_matches(
            actor,
            poise::serenity_prelude::MessageId::new(message),
            nonce,
            before,
            persistence,
            Some(commit),
        )
        .await;
    if result.removed_token.is_none() {
        return false;
    }
    mailbox.recovery_done().mark_done();
    true
}

pub(in crate::services::discord) async fn try_closed(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    expected: Option<&Arc<CancelToken>>,
) -> Option<bool> {
    let proof = match collect_closed_episode_proof(shared, provider, channel).await {
        Ok(Some(proof)) => proof,
        Err(_) => return Some(false),
        Ok(None) => return None,
    };
    if expected.is_some_and(|expected| !Arc::ptr_eq(expected, &proof.actor)) {
        return Some(false);
    }
    let Ok(lease) = SessionTransitionLease::try_acquire(shared.as_ref(), channel) else {
        return Some(false);
    };
    Some(commit_closed_episode_under_transition(shared, &lease, proof).await)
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
