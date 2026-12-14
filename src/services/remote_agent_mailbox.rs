use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

mod store;
pub mod subscriptions;
pub use store::{
    accept, begin_delivery, claim_wake, contains_message, delivery, expire_due, finish_wake,
    historical_channels, mark_delivery_unknown, prune_content, read, record_delivery, reply,
};

pub use crate::domain::outbound::outbox::source::{
    REMOTE_AGENT_REPLY as SOURCE_REPLY, REMOTE_AGENT_TIMEOUT as SOURCE_TIMEOUT,
};
pub const REASON_REPLY: &str = "remote_agent.reply";
pub const REASON_TIMEOUT: &str = "remote_agent.timeout";

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid remote agent input")]
    InvalidInput,
    #[error("remote agent request is not accessible")]
    Denied,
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
    pub discord_message_id: u64,
    pub origin_guild_id: u64,
    pub origin_channel_id: u64,
    pub reply_bot_identity: &'a str,
    pub peer_identity: &'a str,
    pub mailbox_id: &'a str,
    pub text: &'a str,
    pub timeout_secs: i32,
}

#[derive(Clone, Copy)]
pub struct Access<'a> {
    pub peer_identity: &'a str,
    pub mailbox_id: &'a str,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Acceptance {
    pub request_id: Uuid,
    pub duplicate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settlement {
    pub outbox_id: i64,
    pub duplicate: bool,
}

#[derive(serde::Serialize)]
pub struct Request {
    pub request_id: Uuid,
    pub text: String,
}

#[derive(sqlx::FromRow)]
pub struct WakeLease {
    pub request_id: Uuid,
    pub peer_identity: String,
    pub mailbox_id: String,
    pub accepted_at: DateTime<Utc>,
    pub deadline_at: DateTime<Utc>,
    pub lease: Uuid,
    pub attempt: i32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WakeResult {
    Accepted,
    Retry,
    Stop,
}

#[derive(sqlx::FromRow)]
pub struct Delivery {
    pub request_id: Uuid,
    pub reply_bot_identity: String,
    pub origin_channel_id: String,
    pub origin_guild_id: String,
    pub content: String,
    pub source: String,
    pub started_at: Option<DateTime<Utc>>,
    pub message_id_sent: Option<String>,
    pub delivery_state: String,
}

pub async fn historical_message(
    pool: Option<&PgPool>,
    channel: u64,
    message_id: u64,
) -> Result<bool, Error> {
    if !crate::config::remote_agents::has_history(channel) {
        return Ok(false);
    }
    if message_id == 0 {
        return Err(Error::InvalidInput);
    }
    contains_message(pool.ok_or(Error::Storage)?, message_id).await
}

pub async fn local_input_excluded(
    pool: Option<&PgPool>,
    channel: u64,
    message_id: Option<u64>,
) -> bool {
    if crate::config::remote_agents::binding(channel).is_some() {
        return true;
    }
    if let Some(id) = message_id {
        return historical_message(pool, channel, id).await.unwrap_or(true);
    }
    false
}
