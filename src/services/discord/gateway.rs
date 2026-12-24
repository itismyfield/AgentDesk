use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::SharedData;
use super::outbound::delivery::{deliver_outbound, first_raw_message_id};
use super::outbound::message::{
    DiscordOutboundMessage, OutboundOperation, OutboundReferenceContext,
};
use super::outbound::policy::DiscordOutboundPolicy;
use super::outbound::{SerenityOutboundClient, parse_message_id, shared_outbound_deduper};
use crate::domain::outbound::result::DeliveryResult;

mod outbound_messages;
pub use self::outbound_messages::{
    ClassifiedOutboundEditError, ClassifiedOutboundPostError, edit_intake_placeholder,
    edit_outbound_message_classified, send_intake_placeholder,
    send_outbound_message_with_nonce_classified,
};
use outbound_messages::outbound_delivery_error;

pub type GatewayFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[allow(dead_code)]
/// A synthetic id's edit error, classified like Discord's own missing message.
pub(in crate::services::discord) const SYNTHETIC_MESSAGE_EDIT_ERROR: &str =
    "Unknown Message: synthetic id has no Discord message";

pub trait TurnGateway: Send + Sync {
    /// Send guidance with a Discord nonce when the gateway supports it.
    fn send_notice_with_nonce<'a>(
        &'a self,
        _channel_id: ChannelId,
        _content: &'a str,
        _nonce: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, ClassifiedOutboundPostError>> {
        Box::pin(async {
            Err(ClassifiedOutboundPostError::Permanent(
                "gateway does not support posting a notice with a nonce".into(),
            ))
        })
    }

    fn edit_message<'a>(
        &'a self,
        channel_id: ChannelId,
        message_id: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>>;
}

pub struct DiscordGateway {
    http: Arc<serenity::Http>,
    shared: Arc<SharedData>,
}

impl DiscordGateway {
    pub fn new(http: Arc<serenity::Http>, shared: Arc<SharedData>) -> Self {
        Self { http, shared }
    }
}

fn outbound_policy() -> DiscordOutboundPolicy {
    DiscordOutboundPolicy::preserve_inline_content().without_idempotency()
}

fn gateway_outbound_message(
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

impl TurnGateway for DiscordGateway {
    fn send_notice_with_nonce<'a>(
        &'a self,
        channel_id: ChannelId,
        content: &'a str,
        nonce: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, ClassifiedOutboundPostError>> {
        Box::pin(send_outbound_message_with_nonce_classified(
            self.http.clone(),
            self.shared.clone(),
            channel_id,
            content,
            nonce,
        ))
    }

    fn edit_message<'a>(
        &'a self,
        channel_id: ChannelId,
        message_id: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async move {
            // A synthetic id is a turn's in-memory absence: there is no message to edit.
            if super::synthetic_headless_message_id::is_synthetic_headless_message_id_raw(
                message_id.get(),
            ) {
                return Err(SYNTHETIC_MESSAGE_EDIT_ERROR.to_string());
            }
            let client = SerenityOutboundClient::new(self.http.clone(), self.shared.clone());
            let msg = gateway_outbound_message(channel_id, content)
                .with_operation(OutboundOperation::Edit { message_id });
            outbound_delivery_error(deliver_outbound(&client, shared_outbound_deduper(), msg).await)
                .map(|_| ())
        })
    }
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
