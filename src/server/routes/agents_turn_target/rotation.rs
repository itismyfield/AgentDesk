use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::Notify;

use crate::db::session_transcripts::SESSION_ROTATION_PREFIX as PREFIX;
use crate::domain::bot_role::UtilityBotRole;
use crate::server::single_flight::KeyedLocks;
use crate::services::agents::input_result::metadata_origin_id;
use crate::services::message_outbox::{
    LIFECYCLE_NOTIFIER_SOURCE, OutboxMessage, enqueue_outbox_pg_with_exact_origin,
};

pub(in crate::server) mod advance;

static DEFERRED: Notify = Notify::const_new();
pub(in crate::server::routes) static STARTS: LazyLock<KeyedLocks> =
    LazyLock::new(KeyedLocks::default);

#[derive(Deserialize, Serialize)]
pub(in crate::server::routes) struct Rotation {
    pub(in crate::server::routes) node: String,
    pub(in crate::server::routes) agent: String,
    pub(in crate::server::routes) provider: Option<String>,
    pub(in crate::server::routes) channel_id: u64,
    pub(in crate::server::routes) actor: String,
    pub(in crate::server::routes) prompt: String,
    pub(in crate::server::routes) source: Option<String>,
    pub(in crate::server::routes) metadata: Option<serde_json::Value>,
    pub(in crate::server::routes) cleared: bool,
    pub(in crate::server::routes) attempts: u8,
    pub(in crate::server::routes) round: uuid::Uuid,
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
        held: bool,
    ) -> Result<bool, String> {
        let key = self.key();
        let kept: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM kv_meta WHERE key = $1)")
            .bind(&key)
            .fetch_one(pool)
            .await
            .map_err(|error| error.to_string())?;
        if !kept && !held {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO kv_meta (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value =
                (kv_meta.value::jsonb || jsonb_build_object('attempts', 0, 'node', $3::text, 'round', $4::text))::text",
        )
        .bind(&key)
        .bind(json!(self).to_string())
        .bind(&self.node)
        .bind(self.round.to_string())
        .execute(pool)
        .await
        .map_err(|error| error.to_string())?;
        DEFERRED.notify_one();
        Ok(true)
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
        let dedupe = format!("{}:{}", self.key(), self.round);
        enqueue_outbox_pg_with_exact_origin(pool, message, &dedupe, None, None, None, None)
            .await
            .map(drop)
            .map_err(|error| format!("{error:?}"))
    }
}

async fn patch(pool: &PgPool, key: &str, fields: serde_json::Value) -> Result<bool, String> {
    sqlx::query("UPDATE kv_meta SET value = (value::jsonb || $2)::text WHERE key = $1")
        .bind(key)
        .bind(fields)
        .execute(pool)
        .await
        .map(|updated| updated.rows_affected() == 1)
        .map_err(|error| error.to_string())
}
