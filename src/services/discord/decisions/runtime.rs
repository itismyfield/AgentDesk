use std::sync::Arc;

use futures::future::BoxFuture;
use poise::serenity_prelude as discord;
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
    Replied(discord::Error),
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
        logical: discord::ChannelId,
        provider: &'a ProviderKind,
    ) -> BoxFuture<'a, Result<Arc<SharedData>, Error>>;

    fn command(&self) -> BoxFuture<'_, Result<Arc<discord::Http>, Error>>;

    fn notice_target(
        &self,
        http: Arc<discord::Http>,
    ) -> crate::services::routines::discord_port::RoutineInputTarget;

    fn remind(
        &self,
        request: crate::services::routines::discord_port::RoutineTurnStartRequest,
    ) -> BoxFuture<'_, Result<String, Post>>;

    fn deliver<'a>(
        &'a self,
        pool: &'a PgPool,
        channels: (discord::ChannelId, discord::ChannelId),
        provider: &'a ProviderKind,
        pending: Vec<(Uuid, String)>,
    ) -> BoxFuture<'a, Result<(), Error>>;
}

pub(super) async fn binding(
    pool: &PgPool,
    request: &RequestRow,
) -> Result<(discord::ChannelId, ProviderKind), Error> {
    registered(pool, request)
        .await?
        .ok_or_else(|| "decision target binding unavailable".into())
}

pub(super) async fn registered(
    pool: &PgPool,
    request: &RequestRow,
) -> Result<Option<(discord::ChannelId, ProviderKind)>, Error> {
    let logical: discord::ChannelId = request.logical_channel_id.parse()?;
    let bindings =
        crate::db::agents::load_agent_channel_bindings_pg(pool, &request.agent_id).await?;
    let is_logical = |bound: &str| {
        let channel = crate::config::resolve_channel_alias(bound).or_else(|| bound.parse().ok());
        channel == Some(logical.get())
    };
    let provider = bindings.and_then(|bindings| bindings.provider_for_channel(is_logical));
    Ok(provider.map(|kind| (logical, kind)))
}
