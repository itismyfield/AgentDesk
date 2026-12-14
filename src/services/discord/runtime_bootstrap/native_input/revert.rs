use std::sync::{Arc, atomic::Ordering};

use poise::serenity_prelude::{ChannelId, MessageId};

use super::{ProviderKind, SharedData};
use crate::db::dispatched_sessions::{
    hosted_execution::HostedLookup,
    rotation_selector::{SelectorClear, SelectorSnapshot, clear_selector_pg},
};
use crate::services::discord::{
    commands::control::native::{clear_process_reset_pending, clear_session_memory},
    herdr_terminate::resume_activated_clear_host,
    inflight::load_inflight_state_read_only_result,
    receipt_settle::receipt_origins,
    recovery_engine::host_reconcile::claude_row,
    runtime_store::agentdesk_root,
    turn_finalizer::native_effects::NativeEffectPorts,
};
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, ChannelStore, ClearAck, ClearEvent, ClearFence, ClearHostResult,
    Command, Control, EffectCapture, EffectReason, SelectorExpectation, SelectorResult, StoreError,
    boot::RevertRecovery,
};

pub(super) async fn recover(shared: &Arc<SharedData>) -> Result<Arc<RevertRecovery>, StoreError> {
    let base = agentdesk_root().ok_or(StoreError::ForeignRoot)?;
    let root = shared.restart.replay_restart.get().cloned();
    let scope = format!("claude/{}", shared.token_hash);
    let owners = Arc::new(
        tokio::task::spawn_blocking(move || RevertRecovery::discover(root.as_ref(), &base, &scope))
            .await
            .map_err(|error| StoreError::Unreadable(error.to_string()))??,
    );
    let mut unresolved = owners.protected().len() != owners.pending().count();
    for channel in owners.pending() {
        if shared.restart.reconcile_done.load(Ordering::Acquire)
            || shared.restart.shutting_down.load(Ordering::Acquire)
        {
            return Err(StoreError::Reservation(
                "native revert boot authority changed".into(),
            ));
        }
        let owners = owners.clone();
        let mut store = tokio::task::spawn_blocking(move || owners.reopen(channel))
            .await
            .map_err(|error| StoreError::Unreadable(error.to_string()))??;
        resume_clear(shared, &mut store)
            .await
            .map_err(StoreError::Unconfirmed)?;
        dispatch_effects(shared, &mut store)
            .await
            .map_err(StoreError::Unconfirmed)?;
        let id = ChannelId::new(channel);
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            shared,
            &ProviderKind::Claude,
            id,
        );
        store
            .recover_revert_no_key(&persistence, || shared.mailbox(id))
            .await?;
        if store.settlement().revert_obligations() {
            unresolved = true;
        } else if let Some(mailbox) = shared.mailbox_peek(ChannelId::new(channel)) {
            mailbox
                .v2_release_revert_channel()
                .await
                .map_err(StoreError::Unconfirmed)?;
        }
    }
    if unresolved {
        return Err(StoreError::Unconfirmed(
            "native revert has unresolved prior input custody".into(),
        ));
    }
    Ok(owners)
}

async fn dispatch_effects(
    shared: &Arc<SharedData>,
    store: &mut ChannelStore,
) -> Result<(), String> {
    let ids: Vec<_> = store
        .settlement()
        .attempts()
        .filter_map(|(id, attempt)| {
            (matches!(
                attempt.phase,
                AttemptPhase::OutcomeCommitted { .. } | AttemptPhase::CleanupDone { .. }
            ))
            .then(|| id.clone())
        })
        .collect();
    for id in ids {
        drain(shared, store, &id).await?;
    }
    Ok(())
}

async fn drain(
    shared: &Arc<SharedData>,
    store: &mut ChannelStore,
    id: &AttemptId,
) -> Result<(), String> {
    let port = NativeEffectPorts::new(shared, None);
    while port.dispatch(store, id).await?.is_some() {}
    Ok(())
}

async fn resume_clear(shared: &Arc<SharedData>, store: &mut ChannelStore) -> Result<(), String> {
    let Some(fence) = store
        .settlement()
        .clear_fence()
        .filter(|clear| !clear.confirmed())
        .map(|clear| clear.fence().clone())
    else {
        return Ok(());
    };
    let channel = ChannelId::new(store.settlement().channel());
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("native revert clear PG unavailable")?;
    let boot = crate::services::herdr_launch::clear_epoch::begin_clear(
        "claude",
        &shared.token_hash,
        channel.get(),
    );
    let transition = shared
        .session_transition_locks
        .acquire(channel)
        .await
        .map_err(|_| "native revert clear transition busy")?;
    if boot.overlapped_startup() {
        return Err("native revert clear overlaps a launch".into());
    }
    validate_clear_scope(store, &fence, &shared.token_hash, channel)?;

    let transition = if let Some(episode) = &fence.episode {
        recover_cancellation(store, &fence, channel).await?;
        if store.settlement().clear_removal_ready() {
            transition
        } else {
            drop(transition);
            drain(shared, store, &episode.attempt).await?;
            shared
                .session_transition_locks
                .acquire(channel)
                .await
                .map_err(|_| "native revert clear transition busy after effects")?
        }
    } else {
        transition
    };
    if !store.settlement().clear_removal_ready() {
        return Err("native revert clear effects not yet confirmed".into());
    }
    if state_clear(store, &fence)?.discarded().is_none() {
        let queue = fence
            .queue
            .clone()
            .ok_or("native revert clear queue proof missing")?;
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            shared,
            &ProviderKind::Claude,
            channel,
        );
        let mailbox = shared.mailbox(channel);
        mailbox
            .v2_ensure_revert_channel(&persistence, channel)
            .await?;
        let request = fence.request;
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("native revert clear queue not adopted")?
                    .remove_native_clear(&persistence, channel, request, &queue)
            })
            .await?;
        acknowledge(store, ClearAck::Removed(fence.targets.clone())).await?;
    }
    if state_clear(store, &fence)?.selector_result().is_none() {
        let selector = match &fence.selector {
            SelectorExpectation::VerifiedAbsent => {
                if !matches!(
                    claude_row(pool, &shared.token_hash, channel.get()).await,
                    HostedLookup::Missing
                ) {
                    return Err("native revert clear absent selector changed".into());
                }
                SelectorResult::VerifiedAbsent
            }
            SelectorExpectation::Captured(value) => {
                let expected: SelectorSnapshot =
                    serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
                match clear_selector_pg(pool, &expected, fence.request).await? {
                    SelectorClear::Cleared => SelectorResult::Reset,
                    SelectorClear::Superseded => SelectorResult::Superseded,
                    _ => return Err("native revert clear selector not confirmed".into()),
                }
            }
        };
        acknowledge(store, ClearAck::Selector(selector)).await?;
    }
    if state_clear(store, &fence)?.host_result().is_none() {
        if let Some(host) = &fence.host {
            drop(transition);
            let ended = resume_activated_clear_host(shared.clone(), pool, host)
                .await
                .map_err(|error| error.outcome().1)?;
            finish_host(
                shared,
                store,
                &fence,
                channel,
                ClearHostResult::ExactEnd(Box::new(host.clone())),
            )
            .await?;
            drop(ended);
        } else {
            finish_host(
                shared,
                store,
                &fence,
                channel,
                ClearHostResult::VerifiedAbsent,
            )
            .await?;
            drop(transition);
        }
    } else {
        drop(transition);
    }
    if let Some(episode) = &fence.episode {
        drain(shared, store, &episode.attempt).await?;
    }
    if !state_clear(store, &fence)?.confirmed() {
        return Err("native revert clear remains unconfirmed".into());
    }
    Ok(())
}

fn validate_clear_scope(
    store: &ChannelStore,
    fence: &ClearFence,
    token: &str,
    channel: ChannelId,
) -> Result<(), String> {
    let queue = fence
        .queue
        .as_ref()
        .ok_or("native revert clear queue missing")?;
    if !fence.targets.reservations.iter().all(|id| {
        id.namespace == store.namespace()
            && store
                .settlement()
                .attempt(id)
                .and_then(|input| input.attribution.as_ref())
                .is_some_and(|owner| queue.reservation() == Some(&owner.key))
    }) || fence.episode.as_ref().is_some_and(|episode| {
        episode.attempt.namespace != store.namespace()
            || store
                .settlement()
                .attempt(&episode.attempt)
                .and_then(|input| input.attribution.as_ref())
                .is_none_or(|owner| {
                    owner.owning_episode.as_ref() != Some(&episode.episode)
                        || owner.key.attempt.target != episode.target
                })
    }) {
        return Err("native revert clear reservation or episode changed".into());
    }
    if let SelectorExpectation::Captured(value) = &fence.selector {
        let selector: SelectorSnapshot =
            serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
        if !selector.matches_scope("claude", token, channel.get()) {
            return Err("native revert clear selector out of scope".into());
        }
    }
    if fence.host.as_ref().is_some_and(|host| {
        host.row <= 0
            || host.locator.is_empty()
            || host.execution.owner.provider != "claude"
            || host.execution.owner.discord_token_hash != token
            || host.execution.owner.channel_id != channel.get().to_string()
            || host.execution.execution_nonce.is_empty()
            || fence.episode.as_ref().is_some_and(|episode| {
                host.execution.execution_nonce != episode.target.execution_nonce
                    || host.execution.owner.logical_key != episode.target.owner
            })
    }) || (fence.episode.is_some() && fence.host.is_none())
    {
        return Err("native revert clear host out of scope".into());
    }
    Ok(())
}

async fn recover_cancellation(
    store: &mut ChannelStore,
    fence: &ClearFence,
    channel: ChannelId,
) -> Result<(), String> {
    let Some(episode) = &fence.episode else {
        return Ok(());
    };
    if store
        .settlement()
        .attempt(&episode.attempt)
        .is_some_and(|a| a.phase.unresolved())
    {
        let row = load_inflight_state_read_only_result(&ProviderKind::Claude, channel.get())?
            .filter(|row| {
                row.provider == "claude"
                    && row.channel_id == channel.get()
                    && row.user_msg_id == episode.episode.user_message_id
                    && row.born_generation == episode.episode.generation
                    && row.turn_nonce.as_deref() == Some(episode.episode.turn_nonce.as_str())
                    && row.hosted_execution_nonce.as_deref()
                        == Some(episode.target.execution_nonce.as_str())
            })
            .ok_or("native revert clear projection changed")?;
        let saved = Some(serde_json::to_value(&row).map_err(|error| error.to_string())?);
        let capture = EffectCapture {
            row: saved.clone(),
            proof: None,
            origins: receipt_origins(
                &row,
                &ProviderKind::Claude,
                crate::db::turns::TerminalOutcome::Cancelled,
            ),
            confirmed_at: chrono::Utc::now(),
            reason: EffectReason::Outcome,
        };
        store
            .publish_effect(
                episode.attempt.clone(),
                Command::CommitControl(Control::Cancelled { row: saved }),
                capture,
            )
            .await
            .map_err(|error| format!("{error:?}"))?;
    }
    if !state_clear(store, fence)?.cancelled()
        && store
            .settlement()
            .attempt(&episode.attempt)
            .is_some_and(|a| matches!(a.phase.control(), Some(Control::Cancelled { .. })))
    {
        acknowledge(store, ClearAck::Cancelled).await?;
    }
    Ok(())
}

async fn finish_host(
    shared: &Arc<SharedData>,
    store: &mut ChannelStore,
    fence: &ClearFence,
    channel: ChannelId,
    result: ClearHostResult,
) -> Result<(), String> {
    let discarded = state_clear(store, fence)?
        .discarded()
        .ok_or("native revert clear removals missing")?;
    let cleared = crate::services::turn_orchestrator::ClearChannelResult {
        discarded_message_ids: discarded.iter().copied().map(MessageId::new).collect(),
        ..Default::default()
    };
    clear_session_memory(shared, channel).await;
    clear_process_reset_pending(shared, channel).await;
    crate::services::discord::catch_up::retry_state::discard_cleared_backlog(
        shared,
        &ProviderKind::Claude,
        channel,
        &cleared,
    );
    acknowledge(store, ClearAck::Host(result)).await
}

fn state_clear<'a>(
    store: &'a ChannelStore,
    fence: &ClearFence,
) -> Result<&'a crate::services::turn_orchestrator::native_settlement::ClearProgress, String> {
    store
        .settlement()
        .clear_fence()
        .filter(|saved| saved.fence() == fence)
        .ok_or_else(|| "native revert clear fence changed".into())
}

async fn acknowledge(store: &mut ChannelStore, ack: ClearAck) -> Result<(), String> {
    let permit = store
        .settlement()
        .clear_permit()
        .ok_or("native revert clear permit missing")?;
    store
        .commit_clear(ClearEvent::Ack(permit, ack))
        .await
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}
