use serde::{Deserialize, Serialize};

use super::ids::{OutboundChannelId, OutboundMessageId};
use super::key::OutboundDedupKey;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordTransportReceipt {
    pub requested_channel_id: String,
    pub returned_channel_id: String,
    pub message_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackUsed {
    MinimalFallback,
    LengthCompacted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveredMessage {
    pub(crate) channel_id: OutboundChannelId,
    pub(crate) message_id: OutboundMessageId,
    #[cfg(any(test, feature = "test-support"))]
    pub raw_message_id: String,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) raw_message_id: String,
}

impl DeliveredMessage {
    pub fn single_raw(
        channel_id: impl Into<OutboundChannelId>,
        raw_message_id: impl Into<String>,
    ) -> Self {
        let raw_message_id = raw_message_id.into();
        Self {
            channel_id: channel_id.into(),
            message_id: parse_message_id_lossy(&raw_message_id),
            raw_message_id,
        }
    }
}

fn parse_message_id_lossy(raw_message_id: &str) -> OutboundMessageId {
    raw_message_id
        .parse::<u64>()
        .map(OutboundMessageId::new)
        .unwrap_or_else(|_| OutboundMessageId::new(1))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeliveryResult {
    Sent {
        dedup_key: OutboundDedupKey,
        messages: Vec<DeliveredMessage>,
    },
    Fallback {
        dedup_key: OutboundDedupKey,
        messages: Vec<DeliveredMessage>,
        reason: String,
        fallback_used: FallbackUsed,
    },
    Skip {
        reason: String,
    },
    Duplicate {
        dedup_key: OutboundDedupKey,
        existing_messages: Vec<DeliveredMessage>,
    },
    ConfirmedMissing {
        reason: String,
    },
    TransientFailure {
        reason: String,
    },
    PermanentFailure {
        reason: String,
    },
}

pub fn first_raw_message_id(messages: &[DeliveredMessage]) -> Option<String> {
    messages
        .first()
        .map(|message| message.raw_message_id.clone())
}
