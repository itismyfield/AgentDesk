use super::admission::AdmissionTicket;
use crate::services::turn_orchestrator::PendingQueueItem;

pub fn synthetic_original(
    turn_id: &str,
    channel: u64,
    text: &str,
    author: u64,
) -> Result<(PendingQueueItem, AdmissionTicket), String> {
    let message = (turn_id.rsplit(':').next())
        .and_then(|id| id.parse::<u64>().ok())
        .ok_or("reserved source missing")?;
    let generation = crate::services::chat::runtime_store::process_generation();
    let original = synthetic_item(message, channel, text, author, generation)?;
    let ticket = AdmissionTicket::stored(&format!("turn-{channel}-{message}"));
    Ok((original, ticket))
}

pub(super) fn synthetic_item(
    message: u64,
    channel: u64,
    text: &str,
    author: u64,
    generation: u64,
) -> Result<PendingQueueItem, String> {
    serde_json::from_value(serde_json::json!({"author_id":author,
        "author_is_bot":true,"message_id":message,"source_message_ids":[message],
        "channel_id":channel,"queued_generation":generation,"text":text}))
    .map_err(|error| error.to_string())
}
