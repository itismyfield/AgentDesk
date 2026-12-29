use super::key::{OutboundDeliveryId, OutboundOperationKey, OutboundTargetKey};
use super::policy::DiscordOutboundPolicy;
use crate::domain::ids::{ChannelId, MessageId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboundIntent {
    pub idempotency: OutboundDeliveryId,
    pub content: String,
    pub target: OutboundTargetKey,
    pub operation: OutboundOperationKey,
    pub reference: Option<(ChannelId, MessageId)>,
    pub nonce: Option<String>,
    pub embed: Option<serde_json::Value>,
    pub policy: DiscordOutboundPolicy,
}

pub fn notice_links(text: &str, escaped: bool) -> std::borrow::Cow<'_, str> {
    static LINK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)[<‹]?(https?://[^\s<>‹›]+)[>›]?").unwrap()
    });
    if !escaped {
        return LINK.replace_all(text, "<$1>");
    }
    LINK.replace_all(text, |m: &regex::Captures<'_>| {
        format!("<{}>", m[1].replace('\\', ""))
    })
}

pub const NOTICE_COLOR: u32 = 0x3498DB;

pub fn notice_embed(title: &str) -> serde_json::Value {
    serde_json::json!({"title":title,"color":NOTICE_COLOR})
}
impl OutboundIntent {
    pub fn notice(mut self, title: &str) -> Self {
        self.embed = Some(notice_embed(title));
        self
    }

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
            embed: None,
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
