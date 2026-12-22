use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, Http};
use sqlx::PgPool;

use super::clear_report::ClearReport;
use crate::db::discord_audit::{self, Event};
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;

pub(in crate::services::discord) const SESSION_CLEAR_FAILED_RESPONSE: &str =
    "세션을 초기화하지 못했어요. 잠시 후 /clear를 다시 실행해 주세요.";

pub(in crate::services::discord) enum ClearCommand {
    Slash,
    Text,
    #[cfg(unix)]
    SafetyRefusal,
    Http {
        reason: String,
    },
}

impl ClearCommand {
    pub(in crate::services::discord) async fn run(
        self,
        http: &Arc<Http>,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        actor: impl std::fmt::Display,
    ) -> anyhow::Result<ClearReport> {
        self.run_guarded(http, shared, provider, channel, actor, None)
            .await
    }

    pub(in crate::services::discord) async fn run_guarded(
        self,
        http: &Arc<Http>,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        actor: impl std::fmt::Display,
        authority: super::ClearAuthority<'_>,
    ) -> anyhow::Result<ClearReport> {
        let (command, reason) = match self {
            Self::Slash => ("/clear", None),
            Self::Text => ("!clear", None),
            #[cfg(unix)]
            Self::SafetyRefusal => ("/clear", Some("safety_refusal_card".into())),
            Self::Http { reason } => ("POST /api/channels/{id}/clear", Some(reason)),
        };
        if shared.pg_pool.is_none() && authority.is_none() {
            return super::clear_channel_session_state(http, shared, provider, channel, command)
                .await;
        }
        let mut audit = shared.pg_pool.as_ref().map(|pool| {
            let mut audit = ClearAudit::new(pool, channel, actor, command);
            audit.reason = reason;
            audit
        });
        let report = super::clear_channel_session_state_with_audit(
            http,
            shared,
            provider,
            channel,
            command,
            (None, audit.as_mut(), authority),
        )
        .await?;
        if let Some(audit) = audit {
            audit.finish(&report).await;
        }
        Ok(report)
    }
}

pub(super) struct ClearAudit<'a> {
    pool: &'a PgPool,
    key: String,
    channel: String,
    actor: String,
    command: &'static str,
    reason: Option<String>,
    session_key: Option<String>,
    target_upgraded: bool,
    #[cfg(unix)]
    hosted_session_id: Option<i64>,
}

impl<'a> ClearAudit<'a> {
    pub(super) fn new(
        pool: &'a PgPool,
        channel: ChannelId,
        actor: impl std::fmt::Display,
        command: &'static str,
    ) -> Self {
        Self {
            pool,
            key: format!("reset:{}", uuid::Uuid::new_v4()),
            channel: channel.get().to_string(),
            actor: actor.to_string(),
            command,
            reason: None,
            session_key: None,
            target_upgraded: false,
            #[cfg(unix)]
            hosted_session_id: None,
        }
    }

    /// Cleanup can be interrupted after this commit. Preserve the request and target with
    /// a partial outcome until the clear confirms its result.
    pub(super) async fn checkpoint(&mut self, session_key: Option<&str>) {
        self.session_key = session_key.map(str::to_owned);
        self.target_upgraded = false;
        if let Err(error) = self.stage("partial").await {
            tracing::error!(audit_key = self.key, %error, "could not stage clear audit checkpoint");
        }
    }

    pub(super) async fn record_session_key(&mut self, session_key: &str) {
        if self.session_key.as_deref() != Some(session_key) {
            self.session_key = Some(session_key.to_owned());
            self.target_upgraded = true;
            if let Err(error) = self.stage("partial").await {
                tracing::error!(
                    audit_key = self.key,
                    %error,
                    "could not persist resolved session key on clear audit checkpoint"
                );
            } else {
                self.target_upgraded = false;
            }
        }
    }

    #[cfg(unix)]
    pub(super) async fn checkpoint_hosted(&mut self, session_id: i64, session_key: Option<&str>) {
        self.hosted_session_id = Some(session_id);
        let resolved = match session_key {
            Some(key) => Some(key.to_owned()),
            None => self.lookup_hosted_session_key(session_id).await,
        };
        self.checkpoint(resolved.as_deref()).await;
    }

    #[cfg(unix)]
    async fn lookup_hosted_session_key(&self, session_id: i64) -> Option<String> {
        let lookup = async {
            let mut tx = self.pool.begin().await?;
            sqlx::query("SET LOCAL lock_timeout = '900ms'")
                .execute(&mut *tx)
                .await?;
            let key = sqlx::query_scalar::<_, Option<String>>(
                "SELECT session_key FROM sessions WHERE id = $1",
            )
            .bind(session_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok::<_, sqlx::Error>(key.flatten())
        };
        match tokio::time::timeout(std::time::Duration::from_secs(1), lookup).await {
            Ok(Ok(key)) => key,
            Ok(Err(error)) => {
                tracing::warn!(
                    session_id,
                    %error,
                    "could not resolve hosted session key for clear audit"
                );
                None
            }
            Err(_) => {
                tracing::warn!(
                    session_id,
                    "timed out resolving hosted session key for clear audit"
                );
                None
            }
        }
    }

    async fn stage(&self, outcome: &'static str) -> Result<discord_audit::StageOutcome, String> {
        let (entity_type, entity_id) = self
            .session_key
            .as_deref()
            .map_or(("channel", self.channel.as_str()), |key| ("session", key));
        let mut detail = serde_json::json!({
            "channel_id": self.channel,
            "command": self.command,
            "outcome": outcome,
        });
        if let Some(reason) = &self.reason {
            detail["reason"] = serde_json::json!(reason);
        }
        discord_audit::stage(
            self.pool,
            Event {
                key: &self.key,
                entity_type,
                entity_id,
                action: "reset",
                actor: &self.actor,
                detail,
            },
        )
        .await
    }

    #[cfg(unix)]
    async fn refresh_hosted_session_key(&mut self) -> bool {
        if self.session_key.is_none()
            && let Some(session_id) = self.hosted_session_id
            && let Some(key) = self.lookup_hosted_session_key(session_id).await
        {
            self.session_key = Some(key);
            return true;
        }
        false
    }

    #[cfg(not(unix))]
    async fn refresh_hosted_session_key(&mut self) -> bool {
        false
    }

    pub(super) async fn finish(mut self, report: &ClearReport) {
        let target_upgraded = self.refresh_hosted_session_key().await || self.target_upgraded;
        let outcome = if report.confirmed() {
            Some("cleared")
        } else if target_upgraded {
            Some("partial")
        } else {
            None
        };
        if let Some(outcome) = outcome {
            match self.stage(outcome).await {
                Ok(discord_audit::StageOutcome::Staged) => {}
                Ok(discord_audit::StageOutcome::Spooled) => {
                    tracing::warn!(
                        audit_key = self.key,
                        outcome,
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
