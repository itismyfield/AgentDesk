use std::time::{Instant, SystemTime};

use super::{
    ActiveTurnKind, Arc, CancelToken, ChannelId, ChannelMailboxSnapshot, HashMap, Intervention,
    MailboxEnqueueOutcome, MessageId, ProviderKind, SharedData, UserId, queue,
};
use crate::services::turn_orchestrator::{
    InterventionMode, SourceMessageQueuedGeneration, pending_queue_item_to_intervention,
    queued_head::{OriginalGroup, v2::sources::identity, v2_types::InputAttempt},
    read_channel_queue,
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

impl SharedData {
    pub async fn turn_notification_recipient(
        self: &Arc<Self>,
        channel: ChannelId,
        requested_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Option<u64> {
        let turn = mailbox_snapshot(self, channel).await;
        let requester = if turn.active_turn_kind.is_background()
            || turn
                .turn_started_at
                .zip(requested_at)
                .is_some_and(|(start, at)| start > at)
        {
            None
        } else if let Some(owner) = turn.active_request_owner {
            Some(owner)
        } else {
            #[cfg(unix)]
            {
                self.restarted_turn(channel.get(), &turn)
                    .await
                    .and_then(|turn| turn.requester())
            }
            #[cfg(not(unix))]
            {
                None
            }
        };
        let settings = self.settings.read().await;
        requester
            .map(|id| id.get())
            .filter(|id| settings.allows_human_input(*id) && !settings.allowed_bot_ids.contains(id))
            .or(settings.owner_user_id)
            .filter(|id| *id != 0)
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
                if owner.first_screen().is_some() && snapshot.items.first().is_some_and(names) {
                    return Ok(false);
                }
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
    read_channel_queue(&shared.provider, &shared.token_hash, channel)
        .ok()
        .map(|kept| kept.is_some_and(|kept| kept.held_sources().owed.contains(&input.get())))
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

pub use queue::mailbox_try_start_turn_kinded_with_feedback as mailbox_try_start_turn_kinded;

pub fn soft_input(
    message_id: MessageId,
    author_id: UserId,
    text: String,
    metadata: Option<&serde_json::Value>,
    origin: Option<&str>,
    reply_context: Option<String>,
) -> Intervention {
    let generation = super::runtime_store::process_generation();
    let mut source = SourceMessageQueuedGeneration::user_instruction(message_id, generation);
    source.origin_id = metadata
        .and_then(|metadata| metadata.pointer("/human_input/origin_id"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    source.origin = origin.map(str::to_owned);
    Intervention {
        author_id,
        author_is_bot: false,
        message_id,
        queued_generation: generation,
        source_message_ids: vec![message_id],
        source_message_queued_generations: vec![source],
        source_text_segments: Vec::new(),
        text,
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

pub async fn mailbox_enqueue_intervention(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    intervention: Intervention,
) -> MailboxEnqueueOutcome {
    queue::mailbox_enqueue_live_intervention(shared, provider, channel_id, intervention, None).await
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
        if snapshot.v2_queue.is_none() {
            continue;
        }
        if let Some(handle) = shared.mailbox_peek(channel_id)
            && let Ok(Some(items)) = handle
                .v2_request(|slot| Ok(slot.as_ref().map(|owner| owner.snapshot.items.clone())))
                .await
            && !items.is_empty()
        {
            let (wall_time, instant) = (SystemTime::now(), Instant::now());
            queues.insert(
                channel_id,
                items
                    .into_iter()
                    .map(|item| pending_queue_item_to_intervention(item, wall_time, instant))
                    .collect(),
            );
        }
    }
    queues
}
