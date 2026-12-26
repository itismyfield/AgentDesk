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
            slot.as_ref()
                .map(|owner| owner.cancelable())
                .ok_or_else(|| "input owner unavailable".into())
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

pub async fn load_waiting_queue(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Result<ChannelMailboxHandle, String> {
    let (mailbox, adopted) = adopt_waiting_queue(shared, provider, channel_id).await?;
    if adopted {
        Ok(mailbox)
    } else {
        Err("input owner unavailable".into())
    }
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

pub(super) fn original(removed: &[Intervention], id: MessageId) -> Option<Intervention> {
    let input =
        (removed.iter()).find(|i| i.message_id == id || i.source_message_ids.contains(&id))?;
    let text = (input.source_text_segments().into_iter())
        .find(|segment| segment.message_id == id)
        .map_or_else(|| input.text.clone(), |segment| segment.text);
    Some(Intervention {
        message_id: id,
        source_message_ids: vec![id],
        source_message_queued_generations: (input.source_message_queued_generations.iter())
            .filter(|generation| generation.message_id == id)
            .cloned()
            .collect(),
        source_text_segments: Vec::new(),
        text,
        ..input.clone()
    })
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
