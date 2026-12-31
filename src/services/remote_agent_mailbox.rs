use std::collections::HashSet;

use crate::config::remote_agents::{self, Mailbox};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

mod grokbot;
mod loopback;
mod store;
pub mod work;
pub use loopback::{is_home, run, sweep};
pub use store::{
    Destination, PICKED_UP, PULL_PROGRESS, PULL_RECEIPT, PullDisplay, accept, answer, ask,
    destination, finish_pull_display, lock_pull_display, remember_pull_receipt,
};

pub const WAKE_TARGET: &str = "remote-agent-mailbox";

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid remote agent input")]
    InvalidInput,
    #[error("remote agent request is not accessible")]
    Denied,
    #[error("remote agent question contains a credential")]
    Secret,
    #[error("another question to the remote agent is still open")]
    Busy,
    #[error("remote agent request expired")]
    Expired,
    #[error("remote agent request conflicts with the existing record")]
    Conflict,
    #[error("remote agent storage unavailable")]
    Storage,
}

impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::Storage
    }
}

impl From<crate::services::message_outbox::OutboxEnqueueError> for Error {
    fn from(_: crate::services::message_outbox::OutboxEnqueueError) -> Self {
        Self::Storage
    }
}

pub struct NewRequest<'a> {
    pub human_author: bool,
    pub discord_message_id: u64,
    pub origin_guild_id: u64,
    pub origin_channel_id: u64,
    pub reply_bot_identity: u64,
    pub display_name: Option<&'a str>,
    pub service: &'a str,
    pub grok_agent: Option<&'a str>,
    pub mailbox: &'a Mailbox,
    pub text: &'a str,
    pub timeout_secs: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Acceptance {
    pub request_id: Uuid,
    pub duplicate: bool,
}

pub struct Question<'a> {
    pub request_id: Uuid,
    pub caller_agent_id: &'a str,
    pub service: &'a str,
    pub mailbox: &'a Mailbox,
    pub text: &'a str,
}

#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct Call {
    pub request_id: Uuid,
    pub service: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub reply: Option<String>,
    pub deadline_at: DateTime<Utc>,
}

#[derive(serde::Serialize, sqlx::FromRow)]
struct Wake {
    request_id: Uuid,
    service: String,
    text: String,
    #[serde(skip)]
    direct: bool,
    #[serde(skip)]
    deadline_at: DateTime<Utc>,
}

#[derive(Clone, Copy)]
enum WakeResult {
    Accepted,
    Progress,
    Rejected,
    Failed(&'static str),
    Unknown,
    Busy,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    request_id: Uuid,
    kind: Kind,
    service: Option<String>,
    text: String,
}

#[derive(serde::Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Progress,
    Final,
    PickleProgress,
    PickleFinal,
    #[serde(skip)]
    GrokFinal,
}

pub fn install(config: &crate::config::Config, has_work: bool, postgres: bool) {
    let node = if config.cluster.enabled && config.remote_agents.mailbox.is_some() {
        crate::services::cluster::node_registry::resolve_instance_id(&config.cluster)
    } else {
        "single-node".into()
    };
    remote_agents::install(&config.remote_agents, node, has_work, postgres);
}

pub async fn historical_messages(
    pool: Option<&PgPool>,
    mut ids: Vec<u64>,
) -> Result<HashSet<u64>, Error> {
    ids.retain(|id| crate::services::tui_input::input_key::is_discord_key(*id));
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let Some(pool) = pool else {
        if remote_agents::requires_storage() {
            return Err(Error::Storage);
        }
        return Ok(HashSet::new());
    };
    let ids = ids.iter().map(u64::to_string).collect::<Vec<_>>();
    sqlx::query_scalar::<_, String>(
        "SELECT discord_message_id FROM remote_agent_requests WHERE discord_message_id=ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|id| id.parse().map_err(|_| Error::Storage))
    .collect()
}

pub async fn historical_message(pool: Option<&PgPool>, message_id: u64) -> Result<bool, Error> {
    Ok(historical_messages(pool, vec![message_id])
        .await?
        .contains(&message_id))
}

pub async fn local_input_excluded(
    pool: Option<&PgPool>,
    channel: u64,
    message_id: u64,
) -> Result<bool, Error> {
    if remote_agents::binding(channel).is_some() {
        return Ok(true);
    }
    historical_message(pool, message_id).await
}
