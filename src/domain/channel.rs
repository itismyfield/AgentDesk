use chrono::{DateTime, Utc};

use super::ids::{ChannelId, MessageId, UserId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelKind {
    Thread,
    Unknown,
    Other,
}

#[derive(Clone, Debug)]
pub struct ChannelInfo {
    pub id: ChannelId,
    pub guild_id: u64,
    pub name: String,
    pub parent_id: Option<ChannelId>,
    pub kind: ChannelKind,
    pub private: bool,
    pub closed: bool,
    pub thread_created: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug)]
pub struct ChannelMessage {
    pub id: MessageId,
    pub channel_id: ChannelId,
    pub guild_id: Option<u64>,
    pub author_id: UserId,
    pub author_is_bot: bool,
    pub content: String,
}

#[derive(Clone, Debug)]
pub struct MarkedMessage {
    pub channel: ChannelId,
    pub after: MessageId,
    pub mark: NoticeMark,
}

#[derive(Clone, Debug)]
pub enum NoticeMark {
    Footer {
        texts: &'static [&'static str],
        footer: String,
    },
    Setup {
        fragment: String,
        id: Option<MessageId>,
    },
}

#[cfg(any(test, feature = "test-support"))]
impl ChannelInfo {
    pub fn thread_for_test(id: u64, parent: u64) -> Self {
        Self {
            id: ChannelId::new(id),
            guild_id: 1,
            name: "fixture".into(),
            parent_id: Some(ChannelId::new(parent)),
            kind: ChannelKind::Thread,
            private: false,
            closed: false,
            thread_created: None,
        }
    }
}
