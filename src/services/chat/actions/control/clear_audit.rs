use crate::domain::ids::{ChannelId, UserId};
use crate::services::chat::{Data, SharedData, status::HealthRegistry};
use sqlx::PgPool;
use std::sync::Arc;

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

pub(in crate::services::chat) enum ClearRequester<'a> {
    Discord {
        data: &'a Data,
        author: UserId,
        author_is_bot: bool,
    },
    Http {
        registry: &'a HealthRegistry,
        selected: &'a Arc<SharedData>,
        actor: &'a str,
    },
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

mod command {
    use super::super::clear_report::{ClearReport, RemoteClear};
    use super::super::{clear_channel_session_state, clear_with_audit as clear};
    use super::{ClearAudit, ClearCommand, ClearOwnerRefused, ClearRequester};
    use crate::domain::{
        ids::{ChannelId, UserId},
        provider::ProviderKind,
    };
    use crate::services::chat::{
        SharedData, actions::session_owner::remote_clear_owner, queue::input_owner::ingress,
        shared_state::TurnIo,
    };
    use std::sync::Arc;
    impl ClearCommand {
        pub async fn clear_all(
            self,
            io: &TurnIo,
            data: &crate::services::chat::Data,
            channel: ChannelId,
            author: UserId,
            author_is_bot: bool,
        ) -> anyhow::Result<ClearReport> {
            self.clear_open(
                io,
                channel,
                ClearRequester::Discord {
                    data,
                    author,
                    author_is_bot,
                },
            )
            .await
        }

        pub(in crate::services::chat) async fn clear_open(
            self,
            io: &TurnIo,
            channel: ChannelId,
            requester: ClearRequester<'_>,
        ) -> anyhow::Result<ClearReport> {
            let (shared, provider, actor) = match requester {
                ClearRequester::Discord { data, author, .. } => {
                    (&data.shared, &data.provider, author.get().to_string())
                }
                ClearRequester::Http {
                    selected, actor, ..
                } => (selected, &selected.provider, actor.to_owned()),
            };
            let mut report =
                Box::pin(self.clone().run(io, shared, provider, channel, &actor)).await?;
            let Some(pool) = &shared.pg_pool else {
                return Ok(report);
            };
            if !report.confirmed() {
                return Ok(report);
            }
            for p in super::super::super::session_choices::PROVIDERS {
                if p == *provider
                    || !crate::db::agents::has_open_session(pool, channel.get(), p.as_str()).await?
                {
                    continue;
                }
                let (port, target) = match requester {
                    ClearRequester::Discord { author, author_is_bot, .. } => {
                        let Ok(target) = shared.channel_runtime(channel, &p).await else {
                            continue;
                        };
                        let Some(port) = target.shared.turn_io(channel) else {
                            continue;
                        };
                        if !target.shared.accepts_command(author, author_is_bot).await {
                            continue;
                        }
                        (port, target.shared)
                    }
                    ClearRequester::Http { registry, .. } => registry
                        .channel_runtime(channel, Some(p.as_str()))
                        .await
                        .map_err(|error| {
                            tracing::warn!(%channel, ?p, ?error, "open session unavailable for clear");
                            anyhow::anyhow!("{}에 연결할 수 없어 해당 대화를 초기화하지 못했어요.", p.display_name())
                        })?,
                };
                let clear = self.clone().run(&port, &target, &p, channel, &actor);
                let result = Box::pin(clear).await.map_err(|error| match requester {
                    ClearRequester::Discord { .. } => error,
                    ClearRequester::Http { .. } => {
                        anyhow::anyhow!("{} 대화 초기화에 실패했어요. {error}", p.display_name())
                    }
                })?;
                if !result.confirmed() {
                    return Ok(result);
                }
                report.turn_removed |= result.turn_removed;
                report.retried.extend(result.retried);
                if let (Some(all), Some(discarded)) = (&mut report.discarded, result.discarded) {
                    all.extend(discarded);
                }
            }
            let state = crate::db::agents::channel_snapshot(pool, channel.get()).await?;
            if !state["previous"].is_null() {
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
            use crate::services::chat::actions::channel_control::{self, ChannelClearBody};
            use crate::services::chat::actions::move_node;
            use crate::services::chat::actions::node_choice::UNCLEAR;
            let forwarded = matches!(self, Self::Forwarded(_));
            let (command, reason, event) = match self {
                Self::Slash(id) => ("/clear", None, Some(id)),
                Self::Text(id) => ("!clear", None, Some(id)),
                Self::Http { reason } => ("POST /api/channels/{id}/clear", Some(reason), None),
                Self::Forwarded(command) => (command, None, None),
            };
            use crate::db::session_transcripts::{at_clear_request, clear_request_floor};
            let floor = event.unwrap_or_else(clear_request_floor);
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
                if let Some(event) = event {
                    let body = ChannelClearBody {
                        provider: Some(provider.as_str().into()),
                        reason: command.into(),
                        discord_actor: Some(actor.to_string().parse()?),
                        cancel: None,
                        idle_family: None,
                    };
                    let refused = |reason: &str| {
                        tracing::warn!(%channel,%owner,reason,"forwarded clear refused");
                        let text = move_node::message(reason);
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
            let result = clear(
                io,
                shared,
                provider,
                channel,
                Some(command),
                Some(&mut audit),
            );
            let report = at_clear_request(floor, result).await?;
            audit.finish(&report).await;
            Ok(report)
        }
    }
}
