use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, Http, UserId};
use sqlx::PgPool;

use super::clear_report::{ClearReport, ExecutionCleanup};
use crate::db::discord_audit::{self, Event};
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
        let Some(pool) = data.shared.pg_pool.as_ref() else {
            return super::clear_channel_session_state(
                http,
                &data.shared,
                &data.provider,
                channel,
                command,
            )
            .await;
        };
        let mut audit = ClearAudit {
            pool,
            key: format!("reset:{}", uuid::Uuid::new_v4()),
            channel: channel.get().to_string(),
            actor: actor.get().to_string(),
            command,
            session_key: None,
        };
        let report = super::clear_channel_session_state_with_audit(
            http,
            &data.shared,
            &data.provider,
            channel,
            command,
            None,
            Some(&mut audit),
        )
        .await?;
        audit.finish(&report).await;
        Ok(report)
    }
}

pub(super) struct ClearAudit<'a> {
    pool: &'a PgPool,
    key: String,
    channel: String,
    actor: String,
    command: &'static str,
    session_key: Option<String>,
}

impl ClearAudit<'_> {
    /// Cleanup can be interrupted after this commit. Preserve the request and target with
    /// a partial outcome until the clear confirms its result.
    pub(super) async fn checkpoint(&mut self, session_key: Option<&str>) {
        self.session_key = session_key.map(str::to_owned);
        if let Err(error) = self.stage("partial").await {
            tracing::error!(audit_key = self.key, %error, "could not stage clear audit checkpoint");
        }
    }

    #[cfg(unix)]
    pub(super) async fn checkpoint_hosted(&mut self, session_id: i64) {
        let key: Option<String> =
            match sqlx::query_scalar("SELECT session_key FROM sessions WHERE id = $1")
                .bind(session_id)
                .fetch_optional(self.pool)
                .await
            {
                Ok(key) => key.flatten(),
                Err(error) => {
                    tracing::warn!(
                        session_id,
                        %error,
                        "could not resolve hosted session key for clear audit"
                    );
                    None
                }
            };
        self.checkpoint(key.as_deref()).await;
    }

    async fn stage(&self, outcome: &'static str) -> Result<discord_audit::StageOutcome, String> {
        let (entity_type, entity_id) = self
            .session_key
            .as_deref()
            .map_or(("channel", self.channel.as_str()), |key| ("session", key));
        discord_audit::stage(
            self.pool,
            Event {
                key: &self.key,
                entity_type,
                entity_id,
                action: "reset",
                actor: &self.actor,
                detail: serde_json::json!({ "command": self.command, "outcome": outcome }),
            },
        )
        .await
    }

    async fn finish(self, report: &ClearReport) {
        if !cleanup_unconfirmed(report) {
            match self.stage("cleared").await {
                Ok(discord_audit::StageOutcome::Staged) => {}
                Ok(discord_audit::StageOutcome::Spooled) => {
                    tracing::warn!(
                        audit_key = self.key,
                        "clear audit finalization spooled locally for deferred recovery"
                    );
                    return;
                }
                Err(error) => {
                    tracing::error!(audit_key = self.key, %error, "could not finalize clear audit outcome");
                    return;
                }
            }
        }
        if let Err(error) = discord_audit::publish_pending(self.pool, Some(&self.key)).await {
            tracing::warn!(audit_key = self.key, %error, "clear audit publication deferred");
        }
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
