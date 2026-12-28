use chrono::{DateTime, Utc};

use super::ids::ChannelId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelKind {
    Thread,
    Unknown,
    Other,
}

#[derive(Clone, Debug)]
pub struct ChannelInfo {
    pub id: ChannelId,
    pub name: String,
    pub parent_id: Option<ChannelId>,
    pub kind: ChannelKind,
    pub thread_created: Option<DateTime<Utc>>,
}

#[cfg(any(test, feature = "test-support"))]
impl ChannelInfo {
    pub fn thread_for_test(id: u64, parent: u64) -> Self {
        Self {
            id: ChannelId::new(id),
            name: "fixture".into(),
            parent_id: Some(ChannelId::new(parent)),
            kind: ChannelKind::Thread,
            thread_created: None,
        }
    }
}
