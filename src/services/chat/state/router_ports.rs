use std::sync::Arc;

use super::channel::{ChannelRead, ReadFailure, ReadMode};
use crate::domain::channel::ChannelInfo;
use crate::domain::ids::ChannelId;
use crate::services::chat::agy_delivery::recovery_ports::RecordedPort;
use crate::services::cluster::intake_router_hook::owner_record::output::Scope;

use super::super::SharedData;
use crate::domain::provider::ProviderKind;

pub use futures::future::BoxFuture as PortFuture;

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum ManagedReset {
    Applied(Option<String>),
    SaveFailed(String),
    Refused(String),
}

pub enum SeedBlocked {
    Refused(String),
    Unsettled(String),
}

type ReplaySend = dyn Fn(
        ChannelId,
        &'static str,
    ) -> PortFuture<'static, Result<(), Box<dyn std::error::Error + Send + Sync>>>
    + Send
    + Sync;
type ReplayWake = dyn Fn(&Arc<SharedData>, u64) + Send + Sync;

#[derive(Clone)]
pub struct ReplayIo {
    pub send: Arc<ReplaySend>,
    pub wake: Arc<ReplayWake>,
}

type Read = dyn Fn(ChannelId, ReadMode) -> PortFuture<'static, Result<ChannelRead, ReadFailure>>
    + Send
    + Sync;
type Connection = PortFuture<'static, Result<RecordedPort, String>>;
type Connect =
    dyn Fn(Scope, Option<(u64, u64)>, std::sync::Weak<SharedData>) -> Connection + Send + Sync;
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
    pub async fn checked_thread_parent(
        &self,
        channel: ChannelId,
    ) -> Result<Option<ChannelId>, ReadFailure> {
        use crate::domain::channel::ChannelKind;
        use crate::services::channel_roles::config_projection::remember_thread_parent;
        let ChannelRead::Guild(gc, _) = (self.read)(channel, ReadMode::Thread).await? else {
            return Ok(None);
        };
        let parent = gc.parent_id.filter(|_| gc.kind == ChannelKind::Thread);
        if let Some(parent) = parent {
            remember_thread_parent(channel, parent);
        }
        Ok(parent)
    }

    pub async fn channel(&self, id: ChannelId) -> Result<Option<ChannelInfo>, String> {
        (self.read)(id, ReadMode::Direct)
            .await
            .map_err(|e| e.detail)?
            .checked(id)
    }
}

impl SharedData {
    pub fn turn_io(&self, channel: ChannelId) -> Option<TurnIo> {
        (self.messenger(channel).channel)(&self.http, false)
    }

    pub fn gateway_io(&self, channel: ChannelId) -> Option<TurnIo> {
        (self.messenger(channel).channel)(&self.http, true)
    }

    pub async fn channel(&self, id: ChannelId) -> Result<Option<ChannelInfo>, String> {
        self.turn_io(id).ok_or("no http")?.channel(id).await
    }
}
