use super::ids::{OutboundChannelId, OutboundMessageId};
use super::key::{OutboundDeliveryId, OutboundOperationKey, OutboundTargetKey};
use super::policy::DiscordOutboundPolicy;
use crate::domain::ids::ChannelId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboundIntent {
    pub idempotency: OutboundDeliveryId,
    pub content: String,
    pub target: OutboundTargetKey,
    pub operation: OutboundOperationKey,
    pub reference: Option<(OutboundChannelId, OutboundMessageId)>,
    pub nonce: Option<String>,
    pub footer: Option<String>,
    pub policy: DiscordOutboundPolicy,
}

impl OutboundIntent {
    pub fn new(
        correlation_id: impl Into<String>,
        semantic_event_id: impl Into<String>,
        content: impl Into<String>,
        target: OutboundTargetKey,
        policy: DiscordOutboundPolicy,
    ) -> Self {
        Self {
            idempotency: OutboundDeliveryId::new(correlation_id, semantic_event_id),
            content: content.into(),
            target,
            operation: OutboundOperationKey::Send,
            reference: None,
            nonce: None,
            footer: None,
            policy,
        }
    }

    pub fn with_operation(mut self, operation: OutboundOperationKey) -> Self {
        self.operation = operation;
        self
    }
}

pub fn direct_intent(channel: ChannelId, content: &str, paced: bool) -> OutboundIntent {
    OutboundIntent::new(
        "direct",
        "direct",
        content,
        OutboundTargetKey::channel(channel.get()),
        DiscordOutboundPolicy::direct(paced),
    )
}
