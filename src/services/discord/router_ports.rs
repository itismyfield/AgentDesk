use std::sync::Arc;

use crate::domain::ids::ChannelId;
use poise::serenity_prelude as serenity;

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
    &'a Arc<serenity::Http>,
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
        &'a serenity::Context,
        &'a Arc<SharedData>,
        &'a str,
        ChannelId,
        &'a serenity::User,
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
