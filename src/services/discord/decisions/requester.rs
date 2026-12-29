use crate::domain::ids::ChannelId;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use super::runtime;
use crate::db::decisions::{discussion, requests::RequestRow};
use crate::domain::provider::ProviderKind;
use crate::services::discord::bot_runtime::Error;

pub const HEADER: &str = "x-agentdesk-decision-owner";

pub fn well_formed(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn hash(presented: &str) -> Option<String> {
    well_formed(presented).then(|| hex::encode(Sha256::digest(presented.as_bytes())))
}

pub struct Route {
    pub parent: ChannelId,
    pub provider: ProviderKind,
    pub(super) channel: Option<ChannelId>,
}

pub async fn route(pool: &PgPool, request: &RequestRow) -> Result<Route, Error> {
    let caller = discussion::requester(pool, request.request_id).await?;
    if let Some((parent, provider)) = runtime::registered(pool, request).await? {
        let channel = caller.channel.and_then(|id| id.parse().ok());
        return Ok(Route {
            parent,
            provider,
            channel,
        });
    }
    let config = crate::config::snapshot().ok_or("decision configuration unavailable")?;
    let agent = if let Some(id) = caller.project {
        let project = crate::db::projects::find(&mut *pool.acquire().await?, &id).await?;
        crate::services::project_engine::decision::asker(&config, &project).to_owned()
    } else {
        let mut agents = config.workspaces.values().map(|w| &w.decision_agent);
        let first = agents.next().ok_or("decision agent unavailable")?;
        if agents.any(|other| other != first) {
            return Err("ambiguous decision agent".into());
        }
        first.clone()
    };
    let (provider, channel) =
        crate::services::project_engine::agent::parent_of(pool, &agent, None).await?;
    let provider =
        ProviderKind::from_str(&provider).ok_or("decision agent provider unavailable")?;
    Ok(Route {
        parent: ChannelId::new(channel),
        provider,
        channel: None,
    })
}
