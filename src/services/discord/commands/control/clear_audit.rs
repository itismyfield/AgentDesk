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
    let session_key = result
        .as_ref()
        .ok()
        .and_then(|report| report.session_key.as_deref());
    let (entity_type, entity_id) = match session_key {
        Some(key) => ("session", key),
        None => ("channel", channel_id.as_str()),
    };
    let outcome = match result {
        Err(_) => "failed",
        Ok(report) if cleanup_unconfirmed(report) => "partial",
        Ok(_) => "cleared",
    };
    let detail = serde_json::json!({ "command": command, "outcome": outcome });
    if let Err(error) = sqlx::query(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
         VALUES ($1, $2, 'reset', $3, $4)",
    )
    .bind(entity_type)
    .bind(entity_id)
    .bind(actor.get().to_string())
    .bind(detail)
    .execute(pool)
    .await
    {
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
