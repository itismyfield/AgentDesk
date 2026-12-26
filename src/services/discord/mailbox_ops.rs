use std::time::{Instant, SystemTime};

use super::shared_state::catch_up_retry::{
    should_trigger_catch_up_retry, take_catch_up_retry_checkpoint_after_queue_drain,
};
use super::{
    ActiveTurnKind, Arc, AutomaticQueueProgression, CancelToken, ChannelId, ChannelMailboxSnapshot,
    HasPendingSoftQueueResult, HashMap, HydratePendingQueueResult, Intervention,
    MailboxEnqueueOutcome, MailboxTakeNextSoftOutcome, MessageId, ProviderKind, SharedData, UserId,
    apply_queue_exit_feedback, automatic_queue_progression, load_channel_pending_dispatch_marker,
    mailbox_finish, mailbox_has_blocking_active_turn, queue_io, queue_persistence_context,
    schedule_deferred_idle_queue_kickoff, schedule_deferred_idle_queue_kickoff_immediate,
    task_supervisor,
};
use crate::services::turn_orchestrator::{
    pending_queue_item_to_intervention,
    queued_head::{OriginalGroup, v2::sources::identity, v2_types::InputAttempt},
};

pub async fn mailbox_snapshot(
    shared: &SharedData,
    channel_id: ChannelId,
) -> ChannelMailboxSnapshot {
    match shared.mailbox_peek(channel_id) {
        Some(handle) => handle.snapshot().await,
        None => ChannelMailboxSnapshot::no_actor(channel_id),
    }
}

#[cfg(unix)]
async fn received(shared: &SharedData, channel: ChannelId) -> Option<Vec<OriginalGroup>> {
    let owners = shared.restart.native_channel_owners.get()?;
    let owner = owners.existing(channel.get()).await.ok()??;
    let store = owner.try_lock().ok()?;
    let attempts = store.settlement().attempts();
    Some(
        attempts
            .filter_map(|(_, attempt)| {
                let attr = attempt.attribution.as_ref()?;
                let rows = attempt.phase.receipts()?;
                let complete = rows.values().any(|r| r.row < r.end);
                complete.then(|| attr.original_group())
            })
            .collect(),
    )
}

pub async fn mailbox_custody_pending(
    shared: &SharedData,
    channel: ChannelId,
    input: MessageId,
) -> Option<bool> {
    let mailbox = shared.mailbox_peek(channel)?;
    let snapshot = mailbox.try_snapshot().await.ok()?;
    if snapshot.v2_queue.is_some() {
        #[cfg(unix)]
        let received = received(shared, channel).await.unwrap_or_default();
        #[cfg(not(unix))]
        let received: Vec<OriginalGroup> = Vec::new();
        return mailbox
            .v2_request(move |owner| {
                let owner = owner.as_ref().ok_or("V2 owner unavailable")?;
                let snapshot = &owner.snapshot;
                let names = |item: &crate::services::turn_orchestrator::PendingQueueItem| {
                    item.message_id == input.get() || item.source_message_ids.contains(&input.get())
                };
                let delivered = |head: &InputAttempt| {
                    received.iter().any(|(key, members)| {
                        head.attempt.as_ref() == Some(&key.attempt)
                            && head.members().map(identity).eq(members.iter().cloned())
                    })
                };
                let head = snapshot.head_injection.as_ref();
                let consumed = head
                    .filter(|head| delivered(head))
                    .map_or(0, |head| head.members().count());
                Ok(snapshot.items.iter().skip(consumed).any(names)
                    || head.is_some_and(|head| !delivered(head) && head.members().any(names))
                    || (snapshot.retained_inputs.iter())
                        .any(|entry| !delivered(&entry.input) && entry.holds_custody(input.get())))
            })
            .await
            .ok();
    }
    Some(
        snapshot.pending_user_dispatch == Some(input)
            || snapshot.pending_user_dispatch_source_ids.contains(&input)
            || snapshot
                .intervention_queue
                .iter()
                .any(|item| item.message_id == input || item.source_message_ids.contains(&input)),
    )
}

pub fn idle_queue_snapshot_has_pending_or_marker_backlog(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> bool {
    if !snapshot.intervention_queue.is_empty() {
        return true;
    }
    let Some((marker, _)) =
        load_channel_pending_dispatch_marker(provider, &shared.token_hash, channel_id)
    else {
        return false;
    };
    if snapshot
        .recently_valve_cleared_dispatch
        .is_some_and(|(cleared_id, grace_ends_at)| {
            cleared_id == marker.message_id && Instant::now() < grace_ends_at
        })
    {
        return false;
    }
    match (
        snapshot.pending_user_dispatch,
        snapshot.pending_user_dispatch_orphaned_at,
    ) {
        (Some(reserved_id), Some(orphaned_at)) => {
            reserved_id == marker.message_id
                && !snapshot.pending_user_dispatch_lease_held_by_caller
                && Instant::now() >= orphaned_at
        }
        (Some(_), None) => false,
        (None, _) => true,
    }
}

pub fn idle_queue_snapshot_has_kickable_backlog(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> bool {
    let blocked_by_real_turn =
        snapshot.cancel_token.is_some() && !snapshot.active_turn_kind.is_background();
    !blocked_by_real_turn
        && snapshot.recovery_started_at.is_none()
        && idle_queue_snapshot_has_pending_or_marker_backlog(shared, provider, channel_id, snapshot)
}

pub async fn idle_queue_channel_has_kickable_backlog(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> bool {
    idle_queue_snapshot_has_kickable_backlog(shared, provider, channel_id, snapshot)
        && !matches!(
            automatic_queue_progression(shared, provider, channel_id, snapshot),
            AutomaticQueueProgression::BlockedByCappedRetries
        )
}

pub async fn mailbox_try_start_turn(
    shared: &SharedData,
    channel_id: ChannelId,
    cancel_token: Arc<CancelToken>,
    request_owner: UserId,
    user_message_id: MessageId,
) -> bool {
    mailbox_try_start_turn_kinded(
        shared,
        channel_id,
        cancel_token,
        request_owner,
        user_message_id,
        ActiveTurnKind::UserOrAgent,
    )
    .await
}

pub async fn mailbox_try_start_turn_kinded(
    shared: &SharedData,
    channel_id: ChannelId,
    cancel_token: Arc<CancelToken>,
    request_owner: UserId,
    user_message_id: MessageId,
    turn_kind: ActiveTurnKind,
) -> bool {
    queue_io::mailbox_try_start_turn_kinded_with_feedback(
        shared,
        channel_id,
        cancel_token,
        request_owner,
        user_message_id,
        turn_kind,
    )
    .await
}

pub async fn mailbox_enqueue_intervention(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    intervention: Intervention,
) -> MailboxEnqueueOutcome {
    queue_io::mailbox_enqueue_live_intervention(shared, provider, channel_id, intervention, None)
        .await
}

pub async fn mailbox_has_pending_soft_queue(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> HasPendingSoftQueueResult {
    let result = shared
        .mailbox(channel_id)
        .has_pending_soft_queue(queue_persistence_context(shared, provider, channel_id))
        .await;
    apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    result
}

pub fn maybe_schedule_catch_up_retry_after_queue_drain(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    queue_len_after: usize,
) -> bool {
    if !should_trigger_catch_up_retry(queue_len_after) {
        return false;
    }

    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return false;
    };
    if !super::gateway_tenure::retry_may_take(shared, provider) {
        return false;
    }

    let Some(retry_state) =
        take_catch_up_retry_checkpoint_after_queue_drain(shared, channel_id, queue_len_after)
    else {
        return false;
    };

    let shared = Arc::clone(shared);
    let provider = provider.clone();
    task_supervisor::spawn_observed("catch_up_retry_after_queue_drain", async move {
        let retry_checkpoints = HashMap::from([(channel_id, retry_state)]);
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(target: "agentdesk::services::discord",
            "  [{ts}] 🔁 catch-up: retrying channel {} after queue drained to {} item(s)",
            channel_id,
            queue_len_after
        );
        (shared.runtime_ports.catch_up_retry_sweep)(&http, &shared, &provider, &retry_checkpoints)
            .await;
        schedule_deferred_idle_queue_kickoff(
            shared,
            provider,
            channel_id,
            "catch-up retry after queue drain",
        );
    });
    true
}

pub async fn idle_queue_take_next_soft_if_ready(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> MailboxTakeNextSoftOutcome {
    let _transition_guard = match shared
        .session_transition_locks
        .lock(channel_id)
        .try_lock_owned()
    {
        Ok(guard) => guard,
        Err(_) => {
            queue_io::kick_after_transition(
                shared,
                provider,
                channel_id,
                channel_id,
                "idle_take_transition_released",
            );
            return MailboxTakeNextSoftOutcome::default();
        }
    };

    if mailbox_has_blocking_active_turn(shared, channel_id).await {
        return MailboxTakeNextSoftOutcome::default();
    }

    if shared
        .mailbox(channel_id)
        .cancel_active_background_turn_if_current()
        .await
    {
        schedule_deferred_idle_queue_kickoff_immediate(
            shared.clone(),
            provider.clone(),
            channel_id,
            "background_supersede_drain",
        );
        return MailboxTakeNextSoftOutcome::default();
    }

    super::queue_dispatch::mailbox_take_next_automatic_under_transition(
        shared,
        provider,
        channel_id,
        _transition_guard,
    )
    .await
}

pub async fn mailbox_merge_restored_queue_items(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    items: Vec<Intervention>,
) -> HydratePendingQueueResult {
    let persistence = queue_persistence_context(shared, provider, channel_id);
    mailbox_finish::restitution(shared, channel_id, |handle| async move {
        handle
            .merge_restored_queue_items_or_refused(items, persistence)
            .await
    })
    .await
}

pub async fn mailbox_merge_restored_dispatch_marker(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    marker: Intervention,
) -> HydratePendingQueueResult {
    let persistence = queue_persistence_context(shared, provider, channel_id);
    mailbox_finish::restitution(shared, channel_id, |handle| async move {
        handle
            .merge_restored_dispatch_marker_or_refused(marker, persistence)
            .await
    })
    .await
}

pub async fn mailbox_hydrate_pending_queue_from_disk(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Result<
    HydratePendingQueueResult,
    crate::services::turn_orchestrator::registry_purge::MailboxRefusal,
> {
    let persistence = queue_persistence_context(shared, provider, channel_id);
    shared
        .hydrate_pending_queue_from_disk(channel_id, persistence)
        .await
}

pub async fn mailbox_restart_drain_all(
    shared: &SharedData,
    provider: &ProviderKind,
) -> crate::services::turn_orchestrator::RestartDrainAllResult {
    let result = shared
        .mailboxes
        .restart_drain_all(provider, &shared.token_hash)
        .await;
    for failure in &result.persistence_errors {
        tracing::error!(target: "agentdesk::services::discord",
            provider = provider.as_str(),
            channel_id = failure.channel_id.get(),
            error = %failure.error,
            "restart drain failed durable pending-queue persistence for mailbox"
        );
    }
    result
}

pub async fn mailbox_queue_snapshots(shared: &SharedData) -> HashMap<ChannelId, Vec<Intervention>> {
    let mut queues = HashMap::new();
    for (channel_id, snapshot) in shared.mailboxes.snapshot_all().await {
        let mut queue = snapshot.intervention_queue;
        if snapshot.v2_queue.is_some()
            && let Some(handle) = shared.mailbox_peek(channel_id)
            && let Ok(Some(items)) = handle
                .v2_request(|slot| Ok(slot.as_ref().map(|owner| owner.snapshot.items.clone())))
                .await
        {
            let (wall_time, instant) = (SystemTime::now(), Instant::now());
            queue = items
                .into_iter()
                .map(|item| pending_queue_item_to_intervention(item, wall_time, instant))
                .collect();
        }
        if !queue.is_empty() {
            queues.insert(channel_id, queue);
        }
    }
    queues
}
