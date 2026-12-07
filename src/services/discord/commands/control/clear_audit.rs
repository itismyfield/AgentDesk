use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, Http, UserId};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::clear_report::{ClearReport, ExecutionCleanup};
use crate::db::imsg_reply::lock_audit_id;
use crate::services::discord::Data;
use crate::services::imsg_reply::audit_receipts::{flush_deferred, record_deferred};

const CLEAR_STORE: &str = "discord_clear_audit";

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
        if let Some(pool) = data.shared.pg_pool.as_ref()
            && record(pool, channel, actor, command, &result).await
        {
            flush_deferred(pool, CLEAR_STORE, async |entry: &ClearAudit, id| {
                entry.insert_once(pool, id).await
            })
            .await;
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
) -> bool {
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
    let id = Uuid::new_v4();
    let entry = ClearAudit {
        session_key: session_key.map(str::to_owned),
        hosted_session_id,
        actor: actor.get().to_string(),
        detail: json!({
            "audit_id": id, "channel_id": channel_id, "command": command, "outcome": outcome,
        }),
        channel_id,
    };
    record_deferred(pool, CLEAR_STORE, id, &entry, async || {
        entry.insert_once(pool, id).await
    })
    .await
}

#[derive(serde::Deserialize, serde::Serialize)]
struct ClearAudit {
    session_key: Option<String>,
    hosted_session_id: Option<i64>,
    channel_id: String,
    actor: String,
    detail: Value,
}

impl ClearAudit {
    async fn insert_once(&self, pool: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
        let mut tx = lock_audit_id(pool, id).await?;
        sqlx::query(
            "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
             SELECT CASE WHEN session_key IS NULL THEN 'channel' ELSE 'session' END,
                    COALESCE(session_key, $3), 'reset', $4,
                    CASE WHEN session_key IS NULL THEN $5::jsonb
                         ELSE $5::jsonb || jsonb_build_object('session_key', session_key) END
             FROM (SELECT COALESCE($1, (SELECT session_key FROM sessions WHERE id = $2))
                          AS session_key) AS target
             WHERE NOT EXISTS (
                 SELECT 1 FROM audit_logs WHERE action = 'reset'
                   AND detail->>'audit_id' = $6::uuid::text
             )",
        )
        .bind(self.session_key.as_deref())
        .bind(self.hosted_session_id)
        .bind(&self.channel_id)
        .bind(&self.actor)
        .bind(&self.detail)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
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
