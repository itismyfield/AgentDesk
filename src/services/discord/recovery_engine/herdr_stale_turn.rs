//! Recovery of a current hosted turn whose provider finished while its mailbox stayed active.

use std::fs::{File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;

use super::super::{SharedData, herdr_terminate::root_replaced, inflight, turn_finalizer};
use super::o_delivery_progress::{self, Proof};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
};
use crate::services::agent_protocol::{NativeTerminalKind, RuntimeHandoffKind};
use crate::services::claude::herdr_turn::{
    EndedTurn, TurnRead, closed_own_turn, ended_turn_read, not_held,
};
use crate::services::codex_tui::rollout_tail::RolloutRecordDecoder;
use crate::services::provider::{
    CancelToken, ProviderKind, cancel_token_claude_interrupt::HerdrTurnStart,
};
use crate::services::session_host::herdr_endpoints;
use crate::services::tui_o::shadow::{ShadowProvider, capture::Fingerprint};
use poise::serenity_prelude::ChannelId;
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
    let row = inflight::load_inflight_state_read_only(provider, channel.get())?;
    row.herdr_turn_start.as_ref()?;
    Some(release(shared, provider, channel, row).await.is_some())
}

/// The pinned turn's closed record and the host's process check prove it ended; row age is not used.
async fn release(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    row: inflight::InflightTurnState,
) -> Option<()> {
    let read_row = || inflight::load_inflight_state_read_only(provider, channel.get());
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
        || !inflight::row_is_current_generation(&row, generation)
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
        || shared
            .holds_native_projection(
                &row.provider,
                row.channel_id,
                row.effective_finalizer_turn_id(),
                row.born_generation,
                row.turn_nonce.as_deref(),
            )
            .await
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
