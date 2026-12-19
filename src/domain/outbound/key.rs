//! Caller idempotency identity and the structured outbound dedup key.

use serde::{Deserialize, Serialize};

use super::ids::{OutboundChannelId, OutboundMessageId};

/// `correlation_id` groups related attempts; `semantic_event_id` names one event in the group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundDeliveryId {
    pub correlation_id: String,
    pub semantic_event_id: String,
}

impl OutboundDeliveryId {
    pub fn new(correlation_id: impl Into<String>, semantic_event_id: impl Into<String>) -> Self {
        Self {
            correlation_id: correlation_id.into(),
            semantic_event_id: semantic_event_id.into(),
        }
    }

    pub fn key_for(
        &self,
        target: OutboundTargetKey,
        operation: OutboundOperationKey,
    ) -> OutboundDedupKey {
        OutboundDedupKey {
            correlation_id: self.correlation_id.clone(),
            semantic_event_id: self.semantic_event_id.clone(),
            target,
            operation,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ManualOutboundDeliveryId<'a> {
    pub correlation_id: &'a str,
    pub semantic_event_id: &'a str,
}

impl<'a> ManualOutboundDeliveryId<'a> {
    pub fn parse_optional(
        correlation_id: Option<&'a str>,
        semantic_event_id: Option<&'a str>,
    ) -> Result<Option<Self>, &'static str> {
        match (correlation_id, semantic_event_id) {
            (None, None) => Ok(None),
            (Some(correlation_id), Some(semantic_event_id))
                if !correlation_id.trim().is_empty() && !semantic_event_id.trim().is_empty() =>
            {
                Ok(Some(Self {
                    correlation_id,
                    semantic_event_id,
                }))
            }
            _ => Err("correlation_id and semantic_event_id must both be nonblank or omitted"),
        }
    }
}

/// Typed components instead of a joined string, so `("a::b", "c")` and `("a", "b::c")` differ.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OutboundDedupKey {
    #[cfg(any(test, feature = "test-support"))]
    pub correlation_id: String,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) correlation_id: String,
    #[cfg(any(test, feature = "test-support"))]
    pub semantic_event_id: String,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) semantic_event_id: String,
    pub(crate) target: OutboundTargetKey,
    pub(crate) operation: OutboundOperationKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OutboundTargetKey {
    Channel {
        channel: OutboundChannelId,
    },
    Thread {
        parent: OutboundChannelId,
        thread: OutboundChannelId,
    },
}

impl OutboundTargetKey {
    pub fn channel(id: u64) -> Self {
        Self::Channel {
            channel: OutboundChannelId::new(id),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OutboundOperationKey {
    Send,
    Edit { message_id: OutboundMessageId },
}
