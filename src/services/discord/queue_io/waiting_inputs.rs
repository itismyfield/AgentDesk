use super::*;

fn id_string<S: serde::Serializer>(id: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(id)
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct WaitingInput {
    #[serde(serialize_with = "id_string")]
    pub message_id: u64,
    #[serde(serialize_with = "id_string")]
    pub author_id: u64,
    pub queued_at_ms: Option<u64>,
    pub source: &'static str,
    pub text: String,
}

impl WaitingInput {
    pub fn new(
        author: u64,
        message_id: u64,
        at: Option<u64>,
        text: String,
        retained: bool,
    ) -> Self {
        Self {
            message_id,
            author_id: author,
            queued_at_ms: at,
            source: if retained { "retained" } else { "queued" },
            text,
        }
    }

    pub fn retained(&self) -> bool {
        self.source == "retained"
    }
}

pub async fn list_waiting_inputs(
    mailbox: &ChannelMailboxHandle,
) -> Result<Vec<WaitingInput>, String> {
    let mut items = mailbox
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .map_or_else(Vec::new, |owner| owner.cancelable()))
        })
        .await?;
    let queued = items.partition_point(|item| !item.1);
    items[..queued].reverse();
    Ok(items
        .into_iter()
        .map(|(item, retained)| {
            WaitingInput::new(
                item.author_id,
                item.message_id,
                item.created_at_wall_time_ms,
                item.text,
                retained,
            )
        })
        .collect())
}

pub(in crate::services::discord) async fn earlier_steering_input(
    shared: &SharedData,
    channel: ChannelId,
    message: u64,
) -> Result<bool, String> {
    use crate::domain::human_input::{
        is_real_discord_message_id_value as discord_id, is_synthetic_headless_message_id_raw,
    };
    use crate::services::imsg_reply::agy_input::QUEUED_ORIGIN;
    use crate::services::turn_orchestrator::pending_queue_item_to_intervention;
    let persistence = queue_persistence_context(shared, &shared.provider, channel);
    shared
        .mailboxes
        .with_current_mailbox(channel, |mailbox| async move {
            mailbox
                .v2_check_kept_file(&persistence, channel, move |owner| {
                    let (wall, now) = (std::time::SystemTime::now(), std::time::Instant::now());
                    Ok(owner.cancelable().into_iter().any(|(item, retained)| {
                        if retained
                            || item.author_is_bot
                            || item.channel_id.is_some_and(|id| id != channel.get())
                            || item.text.starts_with("DISPATCH:")
                        {
                            return false;
                        }
                        let input = pending_queue_item_to_intervention(item, wall, now);
                        let discord = input.verified_human_origin();
                        input
                            .source_message_queued_generations
                            .iter()
                            .any(|source| {
                                let id = source.message_id.get();
                                let earlier = id != message
                                    && (!discord_id(message) || !discord_id(id) || id < message);
                                let imessage = is_synthetic_headless_message_id_raw(id)
                                    && source.origin.as_deref() == Some(QUEUED_ORIGIN)
                                    && source.origin_id.as_deref().is_some_and(|id| !id.is_empty());
                                earlier
                                    && source.route.is_none_or(|route| route.target == channel)
                                    && (discord || imessage)
                            })
                    }))
                })
                .await
        })
        .await
}

pub async fn load_waiting_queue(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Result<ChannelMailboxHandle, String> {
    let (mailbox, _) = adopt_waiting_queue(shared, provider, channel_id).await?;
    Ok(mailbox)
}

pub async fn adopt_waiting_queue(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Result<(ChannelMailboxHandle, bool), String> {
    let mailbox = shared.mailbox(channel_id);
    let persistence = queue_persistence_context(shared, provider, channel_id);
    let adopted = mailbox.v2_adopt_kept_file(&persistence, channel_id).await?;
    Ok((mailbox, adopted))
}

pub async fn loaded_waiting_inputs(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Result<Vec<WaitingInput>, String> {
    let mailbox = load_waiting_queue(shared, provider, channel_id).await?;
    list_waiting_inputs(&mailbox).await
}

pub async fn record_cancelled(
    shared: &SharedData,
    channel_id: ChannelId,
    events: &[QueueExitEvent],
) -> Vec<u64> {
    let removed: Vec<&Intervention> = (events.iter())
        .filter(|event| event.kind == QueueExitKind::Cancelled)
        .map(|event| &event.intervention)
        .collect();
    let pool = shared.pg_pool.as_ref();
    adk_engine::services::turn_cancel_queue_guard::record_cancelled_inputs(
        pool,
        channel_id,
        &removed,
        "cancel_queued",
    )
    .await
}
