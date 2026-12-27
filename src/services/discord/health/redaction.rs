use poise::serenity_prelude::MessageId;

pub(super) fn visible_serenity_message_id(message_id: Option<MessageId>) -> Option<u64> {
    message_id.map(MessageId::get).filter(|id| *id != 0)
}
