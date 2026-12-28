use std::sync::Arc;

use futures::future::BoxFuture;
use sqlx::PgPool;
use tokio::sync::Notify;
use uuid::Uuid;

use crate::db::decisions::requests::RequestRow;
use crate::domain::provider::ProviderKind;
use crate::services::discord::{Error, SharedData};

pub(super) const LOCK: &str = "decision_publication";

pub(super) static WAKE: Notify = Notify::const_new();

pub(super) fn wake() {
    WAKE.notify_waiters();
}

pub(crate) enum Post {
    Deleted,
    NotSent(Error),
    Answered,
    Replied(Option<u16>, String),
    Unconfirmed(Error),
}

impl<E: Into<Error>> From<E> for Post {
    fn from(error: E) -> Self {
        Self::NotSent(error.into())
    }
}

pub(crate) trait DecisionRuntime: Send + Sync {
    fn bound<'a>(
        &'a self,
        logical: crate::domain::ids::ChannelId,
        provider: &'a ProviderKind,
    ) -> BoxFuture<'a, Result<Arc<SharedData>, Error>>;

    fn remind(
        &self,
        request: crate::services::routines::discord_port::RoutineTurnStartRequest,
    ) -> BoxFuture<'_, Result<String, Post>>;

    fn deliver<'a>(
        &'a self,
        pool: &'a PgPool,
        channels: (crate::domain::ids::ChannelId, crate::domain::ids::ChannelId),
        provider: &'a ProviderKind,
        pending: Vec<(Uuid, String)>,
    ) -> BoxFuture<'a, Result<(), Error>>;
}

pub(super) async fn binding(
    pool: &PgPool,
    request: &RequestRow,
) -> Result<(crate::domain::ids::ChannelId, ProviderKind), Error> {
    registered(pool, request)
        .await?
        .ok_or_else(|| "decision target binding unavailable".into())
}

pub(super) async fn registered(
    pool: &PgPool,
    request: &RequestRow,
) -> Result<Option<(crate::domain::ids::ChannelId, ProviderKind)>, Error> {
    let logical: crate::domain::ids::ChannelId = request.logical_channel_id.parse()?;
    let bindings =
        crate::db::agents::load_agent_channel_bindings_pg(pool, &request.agent_id).await?;
    let is_logical = |bound: &str| {
        let channel = crate::config::resolve_channel_alias(bound).or_else(|| bound.parse().ok());
        channel == Some(logical.get())
    };
    let provider = bindings.and_then(|bindings| bindings.provider_for_channel(is_logical));
    if let Some(owner) = &request.work_owner
        && (!adk_runtime::services::remote_agent_mailbox::work::allowed(owner, &request.agent_id)
            || provider.as_ref().map(|p| p.as_str()) != request.work_provider.as_deref()
            || request.target_channel_id != request.logical_channel_id)
    {
        return Ok(None);
    }
    Ok(provider.map(|kind| (logical, kind)))
}
