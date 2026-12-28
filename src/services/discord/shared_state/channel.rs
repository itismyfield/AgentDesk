use super::{ChannelId, ChannelInfo, PortFuture, ProviderKind, SharedData};
use crate::services::cluster::intake_router_hook::owner_record::output::Scope;
use crate::services::discord::agy_delivery::recovery_ports::RecordedPort;
use crate::services::discord::agy_delivery::recovery_ports::ReplayIo;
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
    pub name: Arc<dyn Fn(ChannelId) -> Option<String> + Send + Sync>,
}

type Read = dyn Fn(ChannelId, ReadMode) -> PortFuture<'static, Result<ChannelRead, ReadFailure>>
    + Send
    + Sync;
type Connect = dyn Fn(Scope) -> PortFuture<'static, Result<RecordedPort, String>> + Send + Sync;
type Archive = dyn Fn(&SharedData, &ProviderKind, ChannelId, Option<&str>) + Send + Sync;
type Notify = dyn Fn(ChannelId, String) -> PortFuture<'static, Result<(), String>> + Send + Sync;
type UploadStatus =
    dyn for<'a> Fn(&'a SharedData, ChannelId, String) -> PortFuture<'a, ()> + Send + Sync;

#[derive(Clone)]
pub struct TurnIo {
    pub read: Arc<Read>,
    pub recorded: Arc<Connect>,
    pub replay: ReplayIo,
    pub archive: Arc<Archive>,
    pub notify: Arc<Notify>,
    pub upload_status: Arc<UploadStatus>,
    pub delete_recap: Arc<dyn Fn(u64, u64) -> PortFuture<'static, ()> + Send + Sync>,
}

impl TurnIo {
    pub async fn channel(&self, id: ChannelId) -> Result<Option<ChannelInfo>, String> {
        (self.read)(id, ReadMode::Direct)
            .await
            .map_err(|e| e.detail)?
            .checked(id)
    }
}

impl SharedData {
    pub fn turn_io(&self) -> Option<TurnIo> {
        (self.runtime_ports.channel)(&self.http, false)
    }

    pub fn gateway_io(&self) -> Option<TurnIo> {
        (self.runtime_ports.channel)(&self.http, true)
    }

    pub async fn channel(&self, id: ChannelId) -> Result<Option<ChannelInfo>, String> {
        self.turn_io().ok_or("no http")?.channel(id).await
    }
}
