use std::sync::Arc;

use super::channel::{ChannelRead, ReadFailure, ReadMode};
use crate::domain::channel::ChannelInfo;
use crate::domain::ids::ChannelId;
use crate::services::cluster::intake_router_hook::owner_record::output::Scope;
use crate::services::discord::agy_delivery::recovery_ports::RecordedPort;

#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::HostedObservation;
use crate::domain::provider::ProviderKind;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::cluster::intake_turn::IntakeRequest;
#[cfg(unix)]
use crate::services::discord::recovery_engine::hosted_attach::HostedSourceAttach;
#[cfg(unix)]
use crate::services::session_host::HostedExecutionReader;
#[cfg(unix)]
use crate::services::turn_orchestrator::{HeadlessTurnStartError, HeadlessTurnStartOutcome};
use crate::services::turn_orchestrator::{Intervention, ResetStart};

use super::super::SharedData;

pub use futures::future::BoxFuture as PortFuture;

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum ManagedReset {
    Applied(Option<String>),
    Refused(String),
}

pub enum SeedBlocked {
    Refused(String),
    Unsettled(String),
}

type ResetPending = for<'a> fn(
    &'a TurnIo,
    &'a Arc<SharedData>,
    &'a ProviderKind,
    ChannelId,
    ChannelId,
    ResetStart<'a>,
) -> PortFuture<'a, Option<ManagedReset>>;

#[cfg(unix)]
type OwnerContext<T> =
    for<'a> fn(&'a Arc<SharedData>, ChannelId, &'a serde_json::Value) -> PortFuture<'a, T>;

#[cfg(unix)]
type AgyCompact =
    for<'a> fn(
        &'a TurnIo,
        &'a Arc<SharedData>,
        &'a str,
        ChannelId,
        (&'a str, crate::domain::ids::UserId),
    ) -> PortFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>>;

#[cfg(unix)]
type AttachRestartedHostedSource = for<'a> fn(
    &'a sqlx::PgPool,
    &'a HostedObservation,
    u64,
    &'a (dyn HostedExecutionReader + Sync),
) -> PortFuture<'a, HostedSourceAttach>;

#[derive(Clone, Copy)]
pub struct RouterPorts {
    #[cfg(unix)]
    pub agy_compact: AgyCompact,
    #[cfg(unix)]
    pub open_conversation: AgyCompact,
    pub owner_wake: fn(&Arc<SharedData>, ChannelId),
    pub promote_readiness_blocked:
        for<'a> fn(&'a Arc<SharedData>, &'a ProviderKind, ChannelId) -> PortFuture<'a, bool>,
    pub owned_original: fn(&IntakeRequest, bool, PendingUploads, bool) -> Intervention,
    #[cfg(unix)]
    pub attach_restarted_hosted_source: AttachRestartedHostedSource,
    pub reset_pending: ResetPending,
    #[cfg(unix)]
    pub resume_owed: fn(Arc<SharedData>, ChannelId) -> PortFuture<'static, ()>,
    #[cfg(unix)]
    pub hosted_seed_permit: OwnerContext<Result<(), SeedBlocked>>,
    #[cfg(unix)]
    pub owner_start_session_key: OwnerContext<Option<String>>,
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
type Connect = dyn Fn(Scope, Option<(u64, u64)>) -> PortFuture<'static, Result<RecordedPort, String>>
    + Send
    + Sync;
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
