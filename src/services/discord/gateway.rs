use std::sync::Arc;

use crate::domain::ids::{ChannelId, MessageId};
use poise::serenity_prelude as serenity;

use super::SharedData;
use super::outbound::delivery::deliver_outbound;
use super::outbound::message::DiscordOutboundMessage;
use super::outbound::policy::DiscordOutboundPolicy;
use super::outbound::{SerenityOutboundClient, shared_outbound_deduper};
use crate::domain::outbound::key::OutboundOperationKey;
use crate::domain::outbound::result::DeliveryResult;
use crate::domain::outbound::result::delivery_message_id;

#[path = "gateway/outbound_messages.rs"]
mod outbound_messages;
pub use self::outbound_messages::{
    ClassifiedOutboundEditError, ClassifiedOutboundPostError, edit_intake_placeholder,
    edit_outbound_message_classified, send_outbound_message_with_nonce_classified,
};

pub(super) fn gateway_outbound_message(
    channel_id: ChannelId,
    content: impl Into<String>,
) -> DiscordOutboundMessage {
    DiscordOutboundMessage::new(
        format!("gateway:{}", channel_id.get()),
        "gateway:no-idempotency",
        content,
        channel_id,
        DiscordOutboundPolicy::preserve_inline_content().without_idempotency(),
    )
}

fn task_card_outbound_message(
    channel_id: ChannelId,
    content: &str,
    nonce: &str,
) -> DiscordOutboundMessage {
    gateway_outbound_message(channel_id, content).with_create_nonce(nonce)
}

#[cfg(test)]
#[path = "gateway/tests"]
mod tests {
    use super::*;

    #[test]
    fn task_notification_card_outbound_message_enforces_nonce_reconciliation() {
        let message = task_card_outbound_message(ChannelId::new(4_055), "card", "adktn123");
        assert_eq!(message.create_nonce.as_deref(), Some("adktn123"));
    }
}
