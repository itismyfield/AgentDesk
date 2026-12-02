//! Serenity conversion for the outbound result values owned by `domain::outbound::result`.

use poise::serenity_prelude::{ChannelId, Message};

use crate::domain::conversation::{ConversationId, MessageRef};
use crate::services::discord::id_bridge::conversation_from_discord;

use crate::domain::outbound::result::DiscordTransportReceipt;

pub(crate) fn transport_receipt_from_message(
    requested: ChannelId,
    message: &Message,
) -> DiscordTransportReceipt {
    transport_receipt_from_refs(
        conversation_from_discord(requested),
        MessageRef {
            conversation: conversation_from_discord(message.channel_id),
            raw: message.id.get().to_string(),
        },
    )
}

pub(crate) fn transport_receipt_from_refs(
    requested: ConversationId,
    returned: MessageRef,
) -> DiscordTransportReceipt {
    DiscordTransportReceipt {
        requested_channel_id: requested.get().to_string(),
        returned_channel_id: returned.conversation.get().to_string(),
        message_id: returned.raw,
    }
}
