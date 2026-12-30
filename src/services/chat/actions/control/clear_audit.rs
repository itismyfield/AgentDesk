use crate::domain::ids::ChannelId;
use sqlx::PgPool;

use super::clear_report::ClearReport;
use crate::db::discord_audit::{self, Event};

pub(in crate::services::chat) const SESSION_CLEAR_FAILED_RESPONSE: &str =
    "세션을 초기화하지 못했어요. 잠시 후 /clear를 다시 실행해 주세요.";

#[derive(Debug, thiserror::Error)]
#[error("세션을 초기화하지 않았어요. {0}")]
struct ClearOwnerRefused(String);

pub(in crate::services::chat::actions) use crate::services::session_host::terminal_choice::SwitchInProgress;

pub fn failure_reply(error: &anyhow::Error) -> String {
    if let Some(refusal) = error.downcast_ref::<SwitchInProgress>() {
        return refusal.to_string();
    }
    error
        .downcast_ref::<ClearOwnerRefused>()
        .map(ToString::to_string)
        .unwrap_or_else(|| SESSION_CLEAR_FAILED_RESPONSE.to_owned())
}

#[derive(Clone)]
pub enum ClearCommand {
    Slash(u64),
    Text(u64),
    Http { reason: String },
    Forwarded(&'static str),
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
    pub(super) offline: Vec<crate::domain::provider::ProviderKind>,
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
            offline: Vec::new(),
            #[cfg(unix)]
            hosted_session_id: None,
        }
    }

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
            crate::config::runtime_root,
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
        if let Err(error) =
            discord_audit::publish_pending(crate::config::runtime_root, self.pool, Some(&self.key))
                .await
        {
            tracing::warn!(audit_key = self.key, %error, "clear audit publication deferred");
        }
    }
}

pub(super) async fn check_offline(
    pool: &PgPool,
    channel: ChannelId,
    offline: &[crate::domain::provider::ProviderKind],
) -> anyhow::Result<()> {
    for p in offline {
        let open = crate::db::agents::has_open_session(pool, channel.get(), p.as_str())
            .await
            .map_err(|_| ClearOwnerRefused("세션 소유 노드를 확인하지 못했어요.".into()))?;
        anyhow::ensure!(!open, "대화가 있는 AI의 연결을 확인해 주세요.");
    }
    Ok(())
}

mod command {
    use super::super::clear_report::{ClearReport, RemoteClear};
    use super::super::{clear_channel_session_state, clear_with_audit as clear};
    use super::{ClearAudit, ClearCommand, ClearOwnerRefused};
    use crate::domain::{ids::ChannelId, provider::ProviderKind};
    use crate::services::chat::{
        SharedData, actions::session_owner::remote_clear_owner, queue::input_owner::ingress,
        shared_state::TurnIo,
    };
    use std::sync::Arc;
    impl ClearCommand {
        fn history_floor(&self, floor: u64, last: u64) -> u64 {
            floor.max(match self {
                Self::Slash(id) => last.max(*id),
                Self::Text(id) => *id,
                Self::Http { .. } | Self::Forwarded(_) => last,
            })
        }

        pub(in crate::services::chat) async fn clear_all(
            self,
            io: &TurnIo,
            data: &crate::services::chat::Data,
            channel: ChannelId,
            user: &poise::serenity_prelude::User,
        ) -> anyhow::Result<ClearReport> {
            let (shared, provider) = (&data.shared, &data.provider);
            let actor = user.id.get();
            let Some(pool) = &shared.pg_pool else {
                return Box::pin(self.run(io, shared, provider, channel, actor)).await;
            };
            use crate::db::agents::update_channel;
            let mut targets = Vec::new();
            let mut offline = Vec::new();
            for p in super::super::super::session::PROVIDERS {
                if p == *provider {
                    continue;
                }
                let target = shared.channel_runtime(channel, &p).await.ok();
                let Some((target, port)) =
                    target.and_then(|t| t.shared.turn_io().map(|io| (t, io)))
                else {
                    offline.push(p);
                    continue;
                };
                anyhow::ensure!(
                    target.shared.accepts_command(user).await,
                    "다른 AI 대화를 초기화할 권한이 없습니다."
                );
                targets.push((target, port));
            }
            let report = Box::pin(
                self.clone()
                    .run_checked(io, shared, provider, channel, &actor, offline),
            )
            .await?;
            if !report.selector_cleared() {
                return Ok(report);
            }
            for (target, io) in targets {
                let result = Box::pin(self.clone().run(
                    &io,
                    &target.shared,
                    &target.provider,
                    channel,
                    &actor,
                ))
                .await?;
                if !result.selector_cleared() {
                    return Ok(result);
                }
            }
            if update_channel(pool, channel.get(), |s| {
                let floor = s["floor"].as_u64().unwrap_or_default();
                let last = s["last"].as_u64().unwrap_or_default();
                s["floor"] = self.history_floor(floor, last).into();
                s["read"] = serde_json::Value::Null;
                !s["previous"].is_null()
            })
            .await?
            {
                shared
                    .transfer_waiting(channel)
                    .await
                    .map_err(anyhow::Error::from_boxed)?;
            }
            Ok(report)
        }

        pub async fn run(
            self,
            io: &TurnIo,
            shared: &Arc<SharedData>,
            provider: &ProviderKind,
            channel: ChannelId,
            actor: impl std::fmt::Display,
        ) -> anyhow::Result<ClearReport> {
            self.run_checked(io, shared, provider, channel, actor, Vec::new())
                .await
        }

        async fn run_checked(
            self,
            io: &TurnIo,
            shared: &Arc<SharedData>,
            provider: &ProviderKind,
            channel: ChannelId,
            actor: impl std::fmt::Display,
            offline: Vec<ProviderKind>,
        ) -> anyhow::Result<ClearReport> {
            use crate::services::chat::actions::{
                channel_control::{self, ChannelClearBody},
                node::{choice::UNCLEAR, movement},
            };
            let forwarded = matches!(self, Self::Forwarded(_));
            let (command, reason, event) = match self {
                Self::Slash(id) => ("/clear", None, Some(id)),
                Self::Text(id) => ("!clear", None, Some(id)),
                Self::Http { reason } => ("POST /api/channels/{id}/clear", Some(reason), None),
                Self::Forwarded(command) => (command, None, None),
            };
            let Some(pool) = shared.pg_pool.as_ref() else {
                anyhow::ensure!(!forwarded, "clear owner unavailable");
                return clear_channel_session_state(io.clone(), shared, provider, channel, command)
                    .await;
            };
            if event.is_some() {
                ingress::command_thread(io, channel).await?;
            }
            if let Some(owner) = remote_clear_owner(shared, pool, provider, channel)
                .await
                .map_err(|error| ClearOwnerRefused(error.to_string()))?
            {
                super::check_offline(pool, channel, &offline).await?;
                if let Some(event) = event {
                    let body = ChannelClearBody {
                        provider: Some(provider.as_str().into()),
                        reason: command.into(),
                        discord_actor: Some(actor.to_string().parse()?),
                        idle_family: None,
                    };
                    let refused = |reason: &str| {
                        tracing::warn!(%channel,%owner,reason,"forwarded clear refused");
                        let text = movement::message(reason);
                        let text = if text == UNCLEAR { reason } else { text };
                        ClearOwnerRefused(format!("노드 `{owner}` · {text}"))
                    };
                    let channel_control::Reply(status, body, _) = channel_control::send(
                        pool,
                        &shared.token_hash,
                        &owner,
                        channel,
                        body,
                        None,
                        &format!("{event}:{}", provider.as_str()),
                    )
                    .await
                    .map_err(refused)?;
                    if let Some(error) = body["error"].as_str() {
                        return Err(refused(error).into());
                    }
                    let remote: RemoteClear =
                        serde_json::from_value(body).map_err(|_| refused("invalid_reply"))?;
                    if remote.refused || remote.cleared != (200..300).contains(&status) {
                        return Err(refused(&remote.notice).into());
                    }
                    return Ok(ClearReport {
                        remote: Some(remote),
                        ..Default::default()
                    });
                }
                return Err(ClearOwnerRefused(format!(
                    "노드 `{owner}`에 초기화 요청을 전달하지 못했어요."
                ))
                .into());
            }
            let mut audit = ClearAudit::new(pool, channel, actor, command);
            audit.reason = reason;
            audit.offline = offline;
            let result = clear(
                io,
                shared,
                provider,
                channel,
                Some(command),
                Some(&mut audit),
            );
            let report = Box::pin(result).await?;
            audit.finish(&report).await;
            Ok(report)
        }
    }
}
