use sqlx::PgPool;
use tokio::sync::Notify;

use crate::db::decisions::requests::{self, RequestRow};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::bot_runtime::Error;

pub const LOCK: &str = "decision_publication";

pub static WAKE: Notify = Notify::const_new();

pub fn wake() {
    WAKE.notify_waiters();
}

pub enum Post {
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

pub async fn binding(
    pool: &PgPool,
    request: &RequestRow,
) -> Result<(ChannelId, ProviderKind), Error> {
    registered(pool, request)
        .await?
        .ok_or_else(|| "decision target binding unavailable".into())
}

async fn bound_provider(
    pool: &PgPool,
    agent: &str,
    logical: ChannelId,
) -> Result<Option<ProviderKind>, Error> {
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pool, agent).await?;
    let is_logical = |bound: &str| channel_id(bound) == Some(logical.get());
    Ok(bindings.and_then(|bindings| bindings.provider_for_channel(is_logical)))
}

fn channel_id(bound: &str) -> Option<u64> {
    crate::config::resolve_channel_alias(bound).or_else(|| bound.parse().ok())
}

pub async fn dm_binding(
    pool: &PgPool,
    recipient: &str,
) -> Result<(ChannelId, ProviderKind), Error> {
    for (agent, channel) in requests::dm_channels(pool, recipient).await? {
        let Some(logical) = channel_id(&channel).filter(|id| *id != 0) else {
            continue;
        };
        let logical = ChannelId::new(logical);
        if let Some(provider) = bound_provider(pool, &agent, logical).await? {
            return Ok((logical, provider));
        }
    }
    Err("decision target binding unavailable".into())
}

pub async fn registered(
    pool: &PgPool,
    request: &RequestRow,
) -> Result<Option<(ChannelId, ProviderKind)>, Error> {
    let logical: ChannelId = request.logical_channel_id.parse()?;
    let provider = bound_provider(pool, &request.agent_id, logical).await?;
    if let Some(owner) = &request.work_owner
        && (!adk_runtime::services::remote_agent_mailbox::work::allowed(owner, &request.agent_id)
            || provider.as_ref().map(|p| p.as_str()) != request.work_provider.as_deref()
            || request.target_channel_id != request.logical_channel_id)
    {
        return Ok(None);
    }
    Ok(provider.map(|kind| (logical, kind)))
}
