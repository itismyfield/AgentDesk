//! Serenity-addressed outbound request envelope and its conversion into the
//! `domain::outbound` key values; Serenity ids stop at this adapter.

use poise::serenity_prelude::{ChannelId, MessageId};

use super::policy::DiscordOutboundPolicy;
use crate::domain::outbound::ids::{OutboundChannelId, OutboundMessageId};
use crate::domain::outbound::intent::OutboundIntent;
pub(crate) use crate::domain::outbound::key::{OutboundDedupKey, OutboundDeliveryId};
use crate::domain::outbound::key::{OutboundOperationKey, OutboundTargetKey};
use crate::services::discord::id_bridge::conversation_from_discord;

/// Operation requested by an outbound message envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboundOperation {
    Send,
    Edit { message_id: MessageId },
}

impl From<OutboundOperation> for OutboundOperationKey {
    fn from(operation: OutboundOperation) -> Self {
        match operation {
            OutboundOperation::Send => Self::Send,
            OutboundOperation::Edit { message_id } => Self::Edit {
                message_id: outbound_message_id(message_id),
            },
        }
    }
}

// Explicit functions: the ID types live in the runtime crate and the Serenity IDs are foreign to both.
pub(crate) fn outbound_channel_id(id: ChannelId) -> OutboundChannelId {
    OutboundChannelId::new(conversation_from_discord(id).get())
}

pub(crate) fn outbound_message_id(id: MessageId) -> OutboundMessageId {
    OutboundMessageId::new(id.get())
}

impl From<OutboundIntent> for DiscordOutboundMessage {
    fn from(intent: OutboundIntent) -> Self {
        let OutboundTargetKey::Channel { channel } = intent.target;
        let operation = match intent.operation {
            OutboundOperationKey::Send => OutboundOperation::Send,
            OutboundOperationKey::Edit { message_id } => OutboundOperation::Edit {
                message_id: MessageId::new(message_id.get()),
            },
        };
        let mut message = Self::new(
            intent.idempotency.correlation_id,
            intent.idempotency.semantic_event_id,
            intent.content,
            ChannelId::new(channel.get()),
            intent.policy,
        );
        message.operation = operation;
        message
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OutboundReferenceContext {
    pub(crate) channel_id: ChannelId,
    pub(crate) message_id: MessageId,
}

impl OutboundReferenceContext {
    pub(crate) fn reply_to(channel_id: ChannelId, message_id: MessageId) -> Self {
        Self {
            channel_id,
            message_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordOutboundMessage {
    pub(crate) idempotency: OutboundDeliveryId,
    /// Raw message body; length policy is applied by the deliver impl.
    pub(crate) content: String,
    pub(crate) target: ChannelId,
    pub(crate) operation: OutboundOperation,
    pub(crate) create_nonce: Option<String>,
    pub(crate) reference: Option<OutboundReferenceContext>,
    pub(crate) summary: Option<String>,
    pub(crate) policy: DiscordOutboundPolicy,
}

impl DiscordOutboundMessage {
    /// Convenience constructor — keeps callsites short while preserving the
    /// "all fields required" invariant.
    pub fn new(
        correlation_id: impl Into<String>,
        semantic_event_id: impl Into<String>,
        content: impl Into<String>,
        target: ChannelId,
        policy: DiscordOutboundPolicy,
    ) -> Self {
        Self {
            idempotency: OutboundDeliveryId::new(correlation_id, semantic_event_id),
            content: content.into(),
            target,
            operation: OutboundOperation::Send,
            create_nonce: None,
            reference: None,
            summary: None,
            policy,
        }
    }

    pub fn with_operation(mut self, operation: OutboundOperation) -> Self {
        self.operation = operation;
        self
    }

    pub(crate) fn with_create_nonce(mut self, nonce: impl Into<String>) -> Self {
        self.create_nonce = Some(nonce.into());
        self
    }

    pub(crate) fn with_reference(mut self, reference: OutboundReferenceContext) -> Self {
        self.reference = Some(reference);
        self
    }

    pub(crate) fn with_summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = Some(summary.into());
        self
    }

    /// Structured dedup key derived from idempotency + target + operation.
    pub(crate) fn dedup_key(&self) -> OutboundDedupKey {
        self.idempotency.key_for(
            OutboundTargetKey::channel(self.target.get()),
            self.operation.into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_target_and_reference_wire_stays_snowflake_strings() {
        for raw in [1, 42, u64::MAX] {
            let target = OutboundTargetKey::channel(raw);
            let intent = OutboundIntent::new(
                "correlation",
                "event",
                "body",
                target,
                DiscordOutboundPolicy::review_notification(),
            );
            let message = DiscordOutboundMessage::from(intent).with_reference(
                OutboundReferenceContext::reply_to(ChannelId::new(raw), MessageId::new(raw)),
            );
            let key = serde_json::to_value(message.dedup_key()).unwrap();
            assert_eq!(message.target.get(), raw);
            assert_eq!(
                key["target"],
                serde_json::json!({"kind": "channel", "channel": raw.to_string()})
            );
            let reference = message.reference.unwrap();
            assert_eq!(
                serde_json::to_value(reference.channel_id).unwrap(),
                raw.to_string()
            );
            assert_eq!(
                serde_json::to_value(reference.message_id).unwrap(),
                raw.to_string()
            );
        }
    }

    #[test]
    fn legacy_u64_channel_binding_still_builds_postgres_arguments() {
        use sqlx::{Arguments, Execute};
        for raw in [1, i64::MAX as u64, u64::MAX] {
            let channel_id: u64 = ChannelId::new(raw).get();
            let mut query =
                sqlx::query::<sqlx::Postgres>("SELECT $1::BIGINT").bind(channel_id as i64);
            assert_eq!(query.take_arguments().unwrap().unwrap().len(), 1);
            assert_eq!(channel_id, raw);
        }
    }
}
