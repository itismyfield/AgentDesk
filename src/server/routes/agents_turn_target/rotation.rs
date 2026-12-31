use std::collections::BTreeSet;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::Notify;

use crate::db::postgres::shared_config::{self, Setting};
use crate::domain::bot_role::UtilityBotRole;
use crate::server::single_flight::KeyedLocks;
use crate::services::agents::input_result::metadata_origin_id;
use crate::services::message_outbox::{
    LIFECYCLE_NOTIFIER_SOURCE, OutboxMessage, enqueue_outbox_pg_with_exact_origin,
};

pub(in crate::server) mod advance;

static DEFERRED: Notify = Notify::const_new();
const PREFIX: &str = "session-rotation:";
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
    #[serde(default)]
    pub(in crate::server::routes) notified_reasons: BTreeSet<String>,
    pub(in crate::server::routes) round: uuid::Uuid,
}

pub(in crate::server::routes) fn new_origin() -> String {
    format!("{PREFIX}{}", uuid::Uuid::new_v4())
}

impl Rotation {
    fn origin(&self) -> String {
        metadata_origin_id(self.metadata.as_ref()).unwrap_or_default()
    }

    fn scope(&self) -> String {
        format!("{}:{}", self.channel_id, self.origin())
    }

    pub(in crate::server::routes) async fn defer(
        &self,
        pool: &PgPool,
        held: bool,
    ) -> Result<bool, String> {
        let scope = self.scope();
        let kept = shared_config::rotation_exists(pool, &scope)
            .await
            .map_err(|error| error.to_string())?;
        if !kept && !held {
            return Ok(false);
        }
        let fields = json!({"attempts": 0, "node": self.node, "round": self.round.to_string()});
        Setting("session-rotation", &scope)
            .put_or_merge(pool, Some(&json!(self).to_string()), fields)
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
            "⚠️ 새 세션을 시작하지 못해 인수인계 글을 보관했어요. 같은 요청 번호(`{origin}`)로 다시 요청하면 이어서 진행해요. {error}"
        );
        let dedupe = format!("{PREFIX}{}:{}", self.scope(), self.round);
        self.notify(pool, "session_rotation.kept", &content, &dedupe)
            .await
    }

    async fn notify_waiting(
        &mut self,
        pool: &PgPool,
        reason: &str,
        message: &str,
    ) -> Result<(), String> {
        if self.notified_reasons.contains(reason) {
            return Ok(());
        }
        let scope = self.scope();
        let content = format!("새 세션을 시작하려고 1분 이상 기다리고 있어요. {message}");
        let dedupe = format!("{PREFIX}{scope}:waiting:{reason}");
        self.notify(pool, "session_rotation.waiting", &content, &dedupe)
            .await?;
        self.notified_reasons.insert(reason.to_owned());
        patch(
            pool,
            &scope,
            json!({"notified_reasons": self.notified_reasons}),
        )
        .await
        .map(drop)
    }

    async fn notify(
        &self,
        pool: &PgPool,
        code: &str,
        content: &str,
        dedupe: &str,
    ) -> Result<(), String> {
        let origin = self.origin();
        let message = OutboxMessage {
            target: &format!("channel:{}", self.channel_id),
            content,
            bot: UtilityBotRole::Notify.alias(),
            source: LIFECYCLE_NOTIFIER_SOURCE,
            reason_code: Some(code),
            session_key: Some(&origin),
        };
        enqueue_outbox_pg_with_exact_origin(pool, message, dedupe, None, None, None)
            .await
            .map(drop)
            .map_err(|error| format!("{error:?}"))
    }
}

async fn patch(pool: &PgPool, scope: &str, fields: serde_json::Value) -> Result<bool, String> {
    Setting("session-rotation", scope)
        .merge(pool, fields)
        .await
        .map_err(|error| error.to_string())
}
