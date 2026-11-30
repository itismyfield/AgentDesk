//! Read-only row witness that lets a quiet Herdr channel's Legacy row read as no session.
use super::*;
use sqlx::PgPool;

/// The row as read. Its turn nonce outlives the turn, so it only dates one read against the next.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub(super) struct Vacancy {
    id: i64,
    provider: Option<String>,
    channel_id: Option<String>,
    status: Option<String>,
    active_turn_nonce: Option<String>,
    active_dispatch_id: Option<String>,
    thread_channel_id: Option<String>,
    hosted_execution: Option<serde_json::Value>,
}

impl Vacancy {
    fn vacant(&self, provider: &ProviderKind, channel: u64) -> bool {
        self.provider.as_deref() == Some(provider.as_str())
            && self.channel_id.as_deref() == Some(channel.to_string().as_str())
            && self.status.as_deref() == Some("disconnected")
            && self.active_dispatch_id.is_none()
            && self.thread_channel_id.is_none()
            && self.hosted_execution.is_none()
    }
}

/// `None` unless a configured Herdr channel's exact row is Legacy; `Err` while that row may run.
pub(super) async fn collect(
    pool: &PgPool,
    provider: &ProviderKind,
    channel: u64,
    exact: &HostedLookup,
) -> Option<Result<Box<Vacancy>, String>> {
    let HostedLookup::Found(found) = exact else {
        return None;
    };
    if found.record != HostedRecord::Legacy
        || !crate::config::session_hosts::has_herdr_endpoint(channel)
    {
        return None;
    }
    let row = sqlx::query_as::<_, Vacancy>(
        "SELECT id, provider, channel_id, status, active_turn_nonce, active_dispatch_id,
                thread_channel_id, hosted_execution
           FROM sessions WHERE id = $1",
    )
    .bind(found.session_id())
    .fetch_optional(pool)
    .await;
    Some(match row {
        Ok(Some(row)) if row.vacant(provider, channel) => Ok(Box::new(row)),
        Ok(Some(_)) => Err("Legacy row is not a vacant channel row".into()),
        Ok(None) => Err("Legacy row disappeared".into()),
        Err(error) => Err(error.to_string()),
    })
}
