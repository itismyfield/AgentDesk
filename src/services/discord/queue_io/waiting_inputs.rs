//! A channel's waiting inputs as `/cancel-queued` sees them, shared by its autocomplete and the HTTP API.
use super::*;

fn id_string<S: serde::Serializer>(id: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(id)
}

/// One input still waiting in a channel mailbox; `retained` was kept back for redelivery.
#[derive(Clone, Debug, serde::Serialize)]
pub struct WaitingInput {
    #[serde(serialize_with = "id_string")]
    pub message_id: u64,
    #[serde(serialize_with = "id_string")]
    pub author_id: u64,
    /// `synthetic` for a system input (author ID 0 or 1), else `bot` or `user`.
    pub author_kind: &'static str,
    pub queued_at_ms: Option<u64>,
    /// `queued` waits for its turn; `retained` was kept after a delivery that did not run.
    pub source: &'static str,
    pub text: String,
}

impl WaitingInput {
    pub fn new(
        author: (u64, bool),
        message_id: u64,
        at: Option<u64>,
        text: String,
        retained: bool,
    ) -> Self {
        Self {
            message_id,
            author_id: author.0,
            author_kind: match author {
                (0 | 1, _) => "synthetic",
                (_, true) => "bot",
                _ => "user",
            },
            queued_at_ms: at,
            source: if retained { "retained" } else { "queued" },
            text,
        }
    }

    pub fn retained(&self) -> bool {
        self.source == "retained"
    }
}

/// Inputs `/cancel-queued` can pick, newest waiting first and retained ones after them.
pub async fn list_waiting_inputs(
    mailbox: &ChannelMailboxHandle,
) -> Result<Vec<WaitingInput>, String> {
    let request = mailbox.v2_request(|slot| {
        slot.as_ref()
            .map(|owner| {
                owner.require_confirmed_snapshot()?;
                Ok(owner.cancelable())
            })
            .transpose()
    });
    if let Some(mut items) = request.await? {
        // Keep newest waiting inputs ahead of retained inputs before the choice limit.
        let queued = items.partition_point(|item| !item.1);
        items[..queued].reverse();
        return Ok(items
            .into_iter()
            .map(|(item, retained)| {
                let author = (item.author_id, item.author_is_bot);
                let at = item.created_at_wall_time_ms;
                WaitingInput::new(author, item.message_id, at, item.text, retained)
            })
            .collect());
    }
    let snapshot = (mailbox.try_snapshot().await).map_err(|error| format!("{error:?}"))?;
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
    Ok((snapshot.intervention_queue.into_iter())
        .filter(|item| item.mode == InterventionMode::Soft)
        .map(|item| {
            let age = item.created_at.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let author = (item.author_id.get(), item.author_is_bot);
            let at = Some(now.saturating_sub(age));
            WaitingInput::new(author, item.message_id.get(), at, item.text, false)
        })
        .collect())
}

/// Brings a queue kept only on disk into the channel mailbox before it is read or cancelled: its
/// owner adopts a V2 file, a legacy file is hydrated, and a queue already loaded stays as it is.
pub async fn load_waiting_queue(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Result<ChannelMailboxHandle, String> {
    let (mailbox, adopted) = adopt_waiting_queue(shared, provider, channel_id).await?;
    if adopted {
        return Ok(mailbox);
    }
    let hydrated = crate::services::discord::mailbox_ops::mailbox_hydrate_pending_queue_from_disk(
        shared, provider, channel_id,
    );
    match hydrated.await {
        Ok(result) => result.persistence_error.map_or(Ok(mailbox), Err),
        Err(refusal) => Err(format!("mailbox: {refusal:?}")),
    }
}

/// Adopts any V2 owner without replaying the V1 queue or its dispatch marker.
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

/// Waiting inputs for the HTTP API, read after `load_waiting_queue`.
pub async fn loaded_waiting_inputs(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Result<Vec<WaitingInput>, String> {
    let mailbox = load_waiting_queue(shared, provider, channel_id).await?;
    list_waiting_inputs(&mailbox).await
}

/// The removed input that carried `id`, narrowed to that one original and its own text.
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

/// Leaves a `cancel_queue_discard` row for every input a queued-input cancel removed.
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
