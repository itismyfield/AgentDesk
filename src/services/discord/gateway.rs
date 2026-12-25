use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::SharedData;
use super::outbound::delivery::deliver_outbound;
use super::outbound::message::{DiscordOutboundMessage, OutboundOperation};
use super::outbound::policy::DiscordOutboundPolicy;
use super::outbound::serenity_reference::delivery_message_id;
use super::outbound::{SerenityOutboundClient, shared_outbound_deduper};
use crate::domain::outbound::result::DeliveryResult;

mod outbound_messages;
pub use self::outbound_messages::{
    ClassifiedOutboundEditError, ClassifiedOutboundPostError, edit_intake_placeholder,
    edit_outbound_message_classified, send_outbound_message_with_nonce_classified,
};

fn outbound_policy() -> DiscordOutboundPolicy {
    DiscordOutboundPolicy::preserve_inline_content().without_idempotency()
}

pub(super) fn gateway_outbound_message(
    channel_id: ChannelId,
    content: impl Into<String>,
) -> DiscordOutboundMessage {
    DiscordOutboundMessage::new(
        format!("gateway:{}", channel_id.get()),
        "gateway:no-idempotency",
        content,
        channel_id,
        outbound_policy(),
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
mod tests {
    use super::*;

    #[test]
    fn task_notification_card_outbound_message_enforces_nonce_reconciliation() {
        let message = task_card_outbound_message(ChannelId::new(4_055), "card", "adktn123");
        assert_eq!(message.create_nonce.as_deref(), Some("adktn123"));
    }
}
