use crate::domain::channel::ChannelInfo;
use crate::domain::ids::ChannelId;
use std::sync::Arc;

#[derive(Clone, Copy)]
pub enum ReadMode {
    Direct,
    Timed(&'static str),
    Fresh(&'static str),
    Thread,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GuildKind {
    Text,
    OpenThread,
    ClosedThread,
    Other,
}

pub enum ChannelRead {
    Guild(ChannelInfo, GuildKind),
    Private(ChannelId),
    Other(ChannelId),
}

impl ChannelRead {
    pub fn checked(&self, channel: ChannelId) -> Result<Option<ChannelInfo>, String> {
        match self {
            Self::Guild(info, _) => Ok(Some(info.clone())),
            Self::Private(id) | Self::Other(id) if *id == channel => Ok(None),
            Self::Private(id) | Self::Other(id) => {
                Err(format!("Discord returned channel {id} for {channel}"))
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{detail}")]
pub struct ReadFailure {
    pub status: Option<u16>,
    pub missing: bool,
    pub detail: String,
}

#[derive(Clone)]
pub struct ChannelCache {
    pub category: Arc<dyn Fn(u64, ChannelId) -> Option<String> + Send + Sync>,
    pub info: Arc<dyn Fn(ChannelId) -> Option<ChannelInfo> + Send + Sync>,
}
