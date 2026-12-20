use poise::serenity_prelude::MessageId;

/// Health endpoints expose Discord message IDs only when they identify a real
/// Discord message. Rebind-origin placeholder IDs are stored as zero and must
/// stay out of operator-facing JSON.
pub(super) fn visible_message_id(raw_id: u64) -> Option<u64> {
    (raw_id != 0).then_some(raw_id)
}

pub(super) fn visible_serenity_message_id(message_id: Option<MessageId>) -> Option<u64> {
    message_id.and_then(|id| visible_message_id(id.get()))
}
