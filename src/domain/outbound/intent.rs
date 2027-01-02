use super::key::{OutboundDeliveryId, OutboundOperationKey, OutboundTargetKey};
use super::policy::OutboundPolicy;
use crate::domain::ids::{ChannelId, MessageId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboundIntent {
    pub idempotency: OutboundDeliveryId,
    pub content: String,
    pub target: OutboundTargetKey,
    pub operation: OutboundOperationKey,
    pub reference: Option<(ChannelId, MessageId)>,
    pub nonce: Option<String>,
    pub notice: Option<NoticeCard>,
    pub policy: OutboundPolicy,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeCard {
    pub title: String,
    pub footer: Option<String>,
    pub url: Option<String>,
}

impl NoticeCard {
    pub fn new(title: &str) -> Self {
        Self {
            title: title.into(),
            footer: None,
            url: None,
        }
    }
}
impl OutboundIntent {
    pub fn notice(mut self, title: &str) -> Self {
        self.notice = Some(NoticeCard::new(title));
        self
    }

    pub fn notice_with_footer(mut self, title: &str, footer: &str) -> Self {
        self.notice = Some(NoticeCard {
            footer: Some(footer.into()),
            ..NoticeCard::new(title)
        });
        self
    }

    pub fn new(
        correlation_id: impl Into<String>,
        semantic_event_id: impl Into<String>,
        content: impl Into<String>,
        target: OutboundTargetKey,
        policy: OutboundPolicy,
    ) -> Self {
        Self {
            idempotency: OutboundDeliveryId::new(correlation_id, semantic_event_id),
            content: content.into(),
            target,
            operation: OutboundOperationKey::Send,
            reference: None,
            nonce: None,
            notice: None,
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
        OutboundPolicy::direct(paced),
    )
}
