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

pub(crate) trait DecisionRuntime: Send + Sync {
    fn bound<'a>(
        &'a self,
        logical: crate::domain::ids::ChannelId,
        provider: &'a ProviderKind,
    ) -> BoxFuture<'a, Result<Arc<SharedData>, Error>>;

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
    let logical: crate::domain::ids::ChannelId = request.logical_channel_id.parse()?;
    let bindings =
        crate::db::agents::load_agent_channel_bindings_pg(pool, &request.agent_id).await?;
    let is_logical = |bound: &str| {
        let channel = crate::config::resolve_channel_alias(bound).or_else(|| bound.parse().ok());
        channel == Some(logical.get())
    };
    let provider = bindings.and_then(|bindings| bindings.provider_for_channel(is_logical));
    Ok((
        logical,
        provider.ok_or("decision target binding unavailable")?,
    ))
}
