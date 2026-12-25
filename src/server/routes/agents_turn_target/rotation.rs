use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::prepare_start;
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::human_input::ExternalHold;
use crate::services::agents::input_result::metadata_origin_id;
use crate::services::discord::health::{HealthRegistry, HttpStart};
use crate::services::message_outbox::{
    LIFECYCLE_NOTIFIER_SOURCE, OutboxMessage, enqueue_outbox_pg_with_exact_origin,
};

const PREFIX: &str = "session-rotation:";
const RECHECK: Duration = Duration::from_secs(2);
const UNKNOWN_WAIT: Duration = Duration::from_secs(60);
const MAX_ATTEMPTS: u8 = 3;
static DEFERRED: Notify = Notify::const_new();

#[derive(Deserialize, Serialize)]
pub(in crate::server::routes) struct Rotation {
    pub(in crate::server::routes) node: String,
    pub(in crate::server::routes) agent: String,
    pub(in crate::server::routes) provider: Option<String>,
    pub(in crate::server::routes) channel: Option<String>,
    pub(in crate::server::routes) channel_id: u64,
    pub(in crate::server::routes) actor: String,
    pub(in crate::server::routes) prompt: String,
    pub(in crate::server::routes) source: Option<String>,
    pub(in crate::server::routes) metadata: Option<serde_json::Value>,
    pub(in crate::server::routes) cleared: bool,
    pub(in crate::server::routes) attempts: u8,
}

enum Step {
    Done,
    Waits,
    Failed { error: String, attempts: u8 },
}

pub(in crate::server::routes) fn new_origin() -> String {
    format!("{PREFIX}{}", uuid::Uuid::new_v4())
}

impl Rotation {
    fn origin(&self) -> String {
        metadata_origin_id(self.metadata.as_ref()).unwrap_or_default()
    }

    fn key(&self) -> String {
        format!("{PREFIX}{}:{}", self.channel_id, self.origin())
    }

    pub(in crate::server::routes) async fn defer(
        &self,
        pool: &PgPool,
        start: &HttpStart,
    ) -> Result<bool, String> {
        let key = self.key();
        let kept: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM kv_meta WHERE key = $1)")
            .bind(&key)
            .fetch_one(pool)
            .await
            .map_err(|error| error.to_string())?;
        if !kept && start.hold().await != Some(ExternalHold::Busy) {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO kv_meta (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value =
                (kv_meta.value::jsonb || jsonb_build_object('attempts', 0, 'node', $3::text))::text",
        )
        .bind(&key)
        .bind(json!(self).to_string())
        .bind(&self.node)
        .execute(pool)
        .await
        .map_err(|error| error.to_string())?;
        DEFERRED.notify_one();
        Ok(true)
    }

    async fn advance(
        &mut self,
        registry: &HealthRegistry,
        pool: &PgPool,
        unknown_since: &mut HashMap<String, Instant>,
    ) -> Result<Step, String> {
        let key = self.key();
        let failed = |error: String, attempts: u8| Step::Failed { error, attempts };
        let target = (
            self.agent.as_str(),
            self.provider.as_deref(),
            self.channel.as_deref(),
        );
        let input = (self.source.clone(), self.metadata.clone());
        let start = match prepare_start(pool, registry, target, input).await {
            Ok(start) => start,
            Err((status, error)) if status.is_client_error() => {
                return Ok(failed(error, self.attempts + 1));
            }
            Err((_, error)) => {
                tracing::warn!(key, error, "session rotation target is not ready");
                return Ok(Step::Waits);
            }
        };
        if start.previous(pool, &self.origin()).await?.is_some() {
            return Ok(Step::Done);
        }
        if start.has_waiting_input().await {
            return Ok(Step::Waits);
        }
        match start.hold().await {
            None => {}
            Some(ExternalHold::Unknown) => {
                let since = *unknown_since
                    .entry(key.clone())
                    .or_insert_with(Instant::now);
                if since.elapsed() < UNKNOWN_WAIT {
                    return Ok(Step::Waits);
                }
            }
            Some(ExternalHold::Busy) => {
                unknown_since.remove(&key);
                return Ok(Step::Waits);
            }
        }
        if !self.cleared {
            if let Err(error) = Box::pin(start.clear(&self.actor)).await {
                return Ok(failed(error, MAX_ATTEMPTS));
            }
            self.cleared = true;
            patch(pool, &key, json!({"cleared": true})).await?;
        }
        Ok(match Box::pin(start.start(self.prompt.clone())).await {
            Ok(_) => Step::Done,
            Err(error) => failed(error.to_string(), self.attempts + 1),
        })
    }

    async fn notify_kept(&self, pool: &PgPool, error: &str) -> Result<(), String> {
        let error = crate::utils::redact::redact_known_secrets(error);
        let error: String = (error.chars().take(200))
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let origin = self.origin();
        let content = format!(
            "⚠️ 새 세션으로 이어가지 못해 인수인계 글을 보관했어요. 같은 `origin_id`(`{origin}`)로 다시 요청하면 이어서 진행해요. 원인: {error}"
        );
        let message = OutboxMessage {
            target: &format!("channel:{}", self.channel_id),
            content: &content,
            bot: UtilityBotRole::Notify.alias(),
            source: LIFECYCLE_NOTIFIER_SOURCE,
            reason_code: Some("session_rotation.kept"),
            session_key: Some(&origin),
        };
        let dedupe = format!("{}:{}", self.key(), uuid::Uuid::new_v4());
        enqueue_outbox_pg_with_exact_origin(pool, message, &dedupe, None, None, None, None)
            .await
            .map(drop)
            .map_err(|error| format!("{error:?}"))
    }
}

async fn patch(pool: &PgPool, key: &str, fields: serde_json::Value) -> Result<(), String> {
    sqlx::query("UPDATE kv_meta SET value = (value::jsonb || $2)::text WHERE key = $1")
        .bind(key)
        .bind(fields)
        .execute(pool)
        .await
        .map(drop)
        .map_err(|error| error.to_string())
}

pub(in crate::server) async fn advance_all(
    registry: &HealthRegistry,
    pool: &PgPool,
    node: &str,
    unknown_since: &mut HashMap<String, Instant>,
) -> Result<bool, String> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT key, value FROM kv_meta WHERE starts_with(key, $1) ORDER BY key")
            .bind(PREFIX)
            .fetch_all(pool)
            .await
            .map_err(|error| error.to_string())?;
    let mut waiting = false;
    for (key, value) in rows {
        let mut rotation: Rotation = match serde_json::from_str(&value) {
            Ok(rotation) => rotation,
            Err(error) => {
                tracing::error!(key, %error, "kept session rotation is unreadable");
                continue;
            }
        };
        if rotation.node != node || rotation.attempts >= MAX_ATTEMPTS {
            continue;
        }
        let settled = match rotation.advance(registry, pool, unknown_since).await {
            Ok(Step::Waits) => {
                waiting = true;
                continue;
            }
            Ok(Step::Done) => sqlx::query("DELETE FROM kv_meta WHERE key = $1")
                .bind(&key)
                .execute(pool)
                .await
                .map(drop)
                .map_err(|error| error.to_string()),
            Ok(Step::Failed { error, attempts }) => {
                tracing::warn!(key, error, attempts, "session rotation failed");
                waiting |= attempts < MAX_ATTEMPTS;
                let told = if attempts >= MAX_ATTEMPTS {
                    rotation.notify_kept(pool, &error).await
                } else {
                    Ok(())
                };
                match told {
                    Ok(()) => patch(pool, &key, json!({"attempts": attempts})).await,
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        };
        unknown_since.remove(&key);
        if let Err(error) = settled {
            tracing::warn!(key, error, "session rotation will be tried again");
            waiting = true;
        }
    }
    Ok(waiting)
}

pub(in crate::server) async fn run(registry: Arc<HealthRegistry>, pool: PgPool, node: String) {
    let mut unknown_since = HashMap::new();
    loop {
        let waiting = advance_all(&registry, &pool, &node, &mut unknown_since)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(error, "kept session rotations could not be read");
                true
            });
        if waiting {
            tokio::time::sleep(RECHECK).await;
        } else {
            DEFERRED.notified().await;
        }
    }
}
