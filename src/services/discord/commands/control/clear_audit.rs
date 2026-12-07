use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, Http, UserId};
use sqlx::PgPool;

use super::clear_report::{ClearReport, ExecutionCleanup};
use crate::services::discord::Data;

pub(in crate::services::discord::commands) enum ClearCommand {
    Slash,
    Text,
}

impl ClearCommand {
    /// The command boundary supplies the Discord author after intake authorization.
    pub(in crate::services::discord::commands) async fn run(
        self,
        http: &Arc<Http>,
        data: &Data,
        channel: ChannelId,
        actor: UserId,
    ) -> anyhow::Result<ClearReport> {
        let command = match self {
            Self::Slash => "/clear",
            Self::Text => "!clear",
        };
        let result = super::clear_channel_session_state(
            http,
            &data.shared,
            &data.provider,
            channel,
            command,
        )
        .await;
        if let Some(pool) = data.shared.pg_pool.as_ref() {
            record(pool, channel, actor, command, &result).await;
        }
        result
    }
}

async fn record(
    pool: &PgPool,
    channel: ChannelId,
    actor: UserId,
    command: &'static str,
    result: &anyhow::Result<ClearReport>,
) {
    let channel_id = channel.get().to_string();
    let (session_key, hosted_session_id) = match result {
        Ok(report) => (report.session_key.as_deref(), report.hosted_session_id),
        Err(_) => (None, None),
    };
    let outcome = match result {
        Err(_) => "failed",
        Ok(report) if cleanup_unconfirmed(report) => "partial",
        Ok(_) => "cleared",
    };
    let detail = serde_json::json!({
        "channel_id": channel_id, "command": command, "outcome": outcome,
    });
    let actor = actor.get().to_string();
    let insert = || {
        sqlx::query(
            "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
             SELECT CASE WHEN session_key IS NULL THEN 'channel' ELSE 'session' END,
                    COALESCE(session_key, $3), 'reset', $4,
                    CASE WHEN session_key IS NULL THEN $5::jsonb
                         ELSE $5::jsonb || jsonb_build_object('session_key', session_key) END
             FROM (SELECT COALESCE($1, (SELECT session_key FROM sessions WHERE id = $2))
                          AS session_key) AS target
             RETURNING id",
        )
        .bind(session_key)
        .bind(hosted_session_id)
        .bind(&channel_id)
        .bind(&actor)
        .bind(&detail)
        .fetch_one(pool)
    };
    let mut saved = insert().await;
    // A rejected statement or pool timeout is safe to retry without running clear again.
    if matches!(
        &saved,
        Err(sqlx::Error::Database(_) | sqlx::Error::PoolTimedOut)
    ) {
        saved = insert().await;
    }
    if let Err(error) = saved {
        tracing::warn!(channel_id = channel.get(), command, %error, "clear audit insert failed");
    }
}

fn cleanup_unconfirmed(report: &ClearReport) -> bool {
    !report.failed.is_empty()
        || report.discarded.is_none()
        || report.transition_busy
        || report.stop_unconfirmed
        || report.end_unconfirmed
        || matches!(
            report.execution,
            Some(ExecutionCleanup::Held(_) | ExecutionCleanup::Pending(_))
        )
}
