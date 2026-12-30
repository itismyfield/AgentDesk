mod card_post;
mod card_render;
mod footer_only_marker;
#[path = "../../discord/task_card.rs"]
pub(super) mod gateway;
mod inline_delivery;
mod store;
mod terminal_identity;
mod transport;

#[cfg(any(test, feature = "test-support"))]
pub mod inline_contract_test_support {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use sqlx::Row;

    use super::*;
    use crate::db::dispatch_test_db::DispatchPostgresTestDb;

    pub const CHANNEL: u64 = 72_280_100;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct WireCall {
        pub(super) bot: String,
        pub(super) content: String,
        pub(super) nonce: String,
        pub(super) message_id: u64,
    }

    #[derive(Default)]
    pub struct Transport {
        pub(super) posts: Mutex<Vec<WireCall>>,
        pub(super) edits: Mutex<Vec<WireCall>>,
        pub(super) committed: Mutex<HashMap<(String, String), (u64, String)>>,
        pub(super) sequence: AtomicU64,
        pub(super) fail_next_edit: AtomicBool,
    }

    impl Transport {
        pub fn counts(&self) -> (usize, usize) {
            (
                self.posts.lock().unwrap().len(),
                self.edits.lock().unwrap().len(),
            )
        }

        pub fn latest(&self) -> WireCall {
            self.edits
                .lock()
                .unwrap()
                .last()
                .cloned()
                .or_else(|| self.posts.lock().unwrap().last().cloned())
                .expect("the exercised entrypoint must make a visible transport call")
        }
    }

    impl TaskCardTransport for Transport {
        async fn post_card(
            &self,
            bot: &CardBot,
            channel_id: u64,
            content: &str,
            nonce: &str,
            _status: Option<&'static str>,
        ) -> Result<u64, TaskCardTransportError> {
            assert_eq!(channel_id, CHANNEL);
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            let (message_id, original) = self
                .committed
                .lock()
                .unwrap()
                .entry((bot.key.clone(), nonce.to_string()))
                .or_insert_with(|| {
                    (
                        72_281_000 + self.sequence.fetch_add(1, Ordering::AcqRel),
                        content.to_string(),
                    )
                })
                .clone();
            self.posts.lock().unwrap().push(WireCall {
                bot: bot.key.clone(),
                content: content.to_string(),
                nonce: nonce.to_string(),
                message_id,
            });
            assert_eq!(
                original, content,
                "a nonce cannot change its committed bytes"
            );
            Ok(message_id)
        }

        async fn edit_card(
            &self,
            bot: &CardBot,
            channel_id: u64,
            message_id: u64,
            content: &str,
            _status: Option<&'static str>,
        ) -> Result<(), TaskCardTransportError> {
            assert_eq!(channel_id, CHANNEL);
            self.edits.lock().unwrap().push(WireCall {
                bot: bot.key.clone(),
                content: content.to_string(),
                nonce: String::new(),
                message_id,
            });
            if self.fail_next_edit.swap(false, Ordering::AcqRel) {
                return Err(TaskCardTransportError::Transient("retry this PATCH".into()));
            }
            Ok(())
        }

        async fn reconcile_card_post(
            &self,
            bot: &CardBot,
            channel_id: u64,
            nonce: &str,
            expected_hash: &str,
            _started_at: chrono::DateTime<chrono::Utc>,
        ) -> CardPostReconcile {
            assert_eq!(channel_id, CHANNEL);
            match self
                .committed
                .lock()
                .unwrap()
                .get(&(bot.key.clone(), nonce.to_string()))
            {
                Some((message_id, content)) if content_hash(content) == expected_hash => {
                    CardPostReconcile::Found(*message_id)
                }
                _ => CardPostReconcile::Ambiguous("no exact legacy POST receipt".into()),
            }
        }
    }

    pub async fn database(label: &str) -> (DispatchPostgresTestDb, PgPool) {
        let database = DispatchPostgresTestDb::try_create("adk_inline_tc", label)
            .await
            .expect("inline contract tests require an isolated PostgreSQL fixture; never skip");
        let pool = database.connect_and_migrate().await;
        (database, pool)
    }

    pub fn clients(provider: &str) -> CardDeliveryClients {
        CardDeliveryClients::new([
            CardBot::new("notify"),
            CardBot::new(provider_bot_key(provider)),
        ])
    }

    pub fn assert_inline(call: &WireCall, provider: &str, icon: &str, text: &str) {
        assert_eq!(call.bot, provider_bot_key(provider));
        assert!(call.message_id > 0);
        assert!(call.nonce.len() <= 25);
        let (visible, _) =
            crate::domain::outbound::alert_origin::strip_operational_alert_origin(&call.content);
        assert!(visible.starts_with(&format!("-# {icon} ")), "{call:?}");
        assert!(call.content.contains(text), "{call:?}");
        assert_eq!(call.content.lines().count(), 1, "{call:?}");
        assert!(!call.content.chars().any(char::is_control), "{call:?}");
        assert!(!call.content.contains(['\u{2028}', '\u{2029}']), "{call:?}");
        assert!(call.content.encode_utf16().count() <= 2_000, "{call:?}");
        assert!(!call.content.contains("```"), "{call:?}");
        assert!(!call.content.contains("**"), "{call:?}");
        assert!(!call.content.contains("-# task "), "{call:?}");
    }

    pub async fn deliver(
        pool: &PgPool,
        transport: &Transport,
        event: &TaskCardEvent,
    ) -> CardEnsureOutcome {
        ensure_card(
            Some(pool),
            &clients(&event.scope.provider),
            transport,
            event,
        )
        .await
        .expect("the real task-card entrypoint must deliver the selected surface contract")
    }

    #[derive(Debug, PartialEq, Eq)]
    pub struct Snapshot {
        pub(super) bot: String,
        pub(super) nonce: String,
        pub(super) message: Option<i64>,
        pub(super) revision: i32,
        pub count: i64,
        pub content: String,
        pub(super) hash: String,
    }

    pub async fn snapshot(pool: &PgPool, event: &TaskCardEvent) -> Snapshot {
        let row = sqlx::query(
            "SELECT bot_key, discord_nonce, discord_message_id, revision, update_count,
                rendered_content, content_hash
         FROM task_notification_card_state
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4",
        )
        .bind(i64::try_from(event.scope.channel_id).unwrap())
        .bind(&event.scope.provider)
        .bind(&event.scope.session_key)
        .bind(&event.scope.event_key)
        .fetch_one(pool)
        .await
        .expect("load the exact PG card state exercised by ensure_card");
        Snapshot {
            bot: row.get("bot_key"),
            nonce: row.get("discord_nonce"),
            message: row.get("discord_message_id"),
            revision: row.get("revision"),
            count: row.get("update_count"),
            content: row.get("rendered_content"),
            hash: row.get("content_hash"),
        }
    }
}
#[cfg(test)]
pub(super) mod inline_contract_tests;
#[cfg(test)]
mod tests;

use sqlx::PgPool;

use crate::domain::outbound::key::{
    outbound_fingerprint as fingerprint, outbound_full_fingerprint as full_fingerprint,
};

use self::card_post::deliver_card_post_claim;
pub use self::card_post::nonce_retry_allowed;
use self::inline_delivery::deliver_claim;
#[cfg(unix)]
pub const CARD_RETENTION_DAYS: i64 = store::RETENTION_DAYS;
pub(in crate::services::chat) use self::terminal_identity::footer_background_marker_session_key;
pub use transport::{
    CardBot, CardDeliveryClients, CardPostReconcile, TaskCardTransport, TaskCardTransportError,
};

use self::store::{CardClaim, ClaimedCard};

impl CardDeliveryClients {
    fn for_event(&self, event: &TaskCardEvent) -> Option<&CardBot> {
        if event.payload.is_completion_card() {
            self.bots.first()
        } else {
            self.by_key(&provider_bot_key(&event.scope.provider))
        }
    }
}

pub fn provider_bot_key(provider: &str) -> String {
    format!("provider:{}", provider.trim().to_ascii_lowercase())
}

use event::TaskCardPayload;
pub(super) use event::TaskCardScope;
pub use event::{CardEnsureError, TaskCardEvent};
mod event {
    #[derive(Clone, Debug)]
    pub(in crate::services::chat) struct TaskCardScope {
        pub(super) channel_id: u64,
        pub(super) provider: String,
        pub(super) session_key: String,
        pub(super) event_key: String,
        pub(super) terminal_delivery_fingerprint: Option<String>,
    }

    #[derive(Clone, Debug)]
    #[allow(clippy::large_enum_variant)]
    pub(super) enum TaskCardPayload {
        Task(super::super::tui_task_card::TaskNotification),
        Subagent(String),
        Part {
            content: String,
            status: Option<&'static str>,
        },
    }

    #[derive(Clone, Debug)]
    pub struct TaskCardEvent {
        pub(super) scope: TaskCardScope,
        pub(super) task_id: Option<String>,
        pub(super) tool_use_id: Option<String>,
        pub(super) payload: TaskCardPayload,
    }

    #[derive(Debug, thiserror::Error)]
    pub enum CardEnsureError {
        #[error("task card delivery is busy: {0}")]
        Busy(String),
        #[error("task card delivery is transient: {0}")]
        Transient(String),
        #[error("task card delivery failed permanently: {0}")]
        Permanent(String),
        #[error("task card delivery is ambiguous and fail-closed: {0}")]
        Ambiguous(String),
        #[error("task card state error: {0}")]
        Store(String),
    }
}
impl TaskCardEvent {
    pub fn supports_footer_deferral(&self) -> bool {
        self.task_id.is_some() || self.tool_use_id.is_some()
    }

    pub(super) fn event_key(&self) -> &str {
        &self.scope.event_key
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardDisposition {
    Created,
    Existing,
    Edited,
    Replaced,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardEnsureOutcome {
    pub message_id: u64,
    pub bot_key: String,
    pub disposition: CardDisposition,
}

pub async fn record_footer_only(
    pool: Option<&PgPool>,
    event: &TaskCardEvent,
) -> Result<(), CardEnsureError> {
    let content = event.payload.render(1);
    store::record_footer_only(pool, &event.scope, &content, &content_hash(&content))
        .await
        .map_err(CardEnsureError::Store)
}

pub async fn ensure_card_with_shared(
    shared: &super::SharedData,
    clients: &CardDeliveryClients,
    transport: &impl TaskCardTransport,
    event: &TaskCardEvent,
) -> Result<CardEnsureOutcome, CardEnsureError> {
    ensure_card(shared.pg_pool.as_ref(), clients, transport, event).await
}

async fn ensure_card<T: TaskCardTransport>(
    pool: Option<&PgPool>,
    clients: &CardDeliveryClients,
    transport: &T,
    event: &TaskCardEvent,
) -> Result<CardEnsureOutcome, CardEnsureError> {
    if event.payload.is_completion_card() && !event.payload.is_monitor() {
        let body = event.payload.render(1);
        if crate::domain::message_split::needs_multiple_messages(&body) {
            let mut first = None;
            for (index, content) in crate::domain::message_split::split_message(&body)
                .into_iter()
                .enumerate()
            {
                let mut part = event.clone();
                if index != 0 {
                    let key = |key: &str| full_fingerprint(&["card-part", key, &index.to_string()]);
                    part.scope.event_key = key(&event.scope.event_key);
                    part.scope.terminal_delivery_fingerprint = event
                        .scope
                        .terminal_delivery_fingerprint
                        .as_deref()
                        .map(key);
                }
                part.payload = TaskCardPayload::Part {
                    content,
                    status: event.payload.card_status(),
                };
                let outcome = ensure_single_card(pool, clients, transport, &part).await?;
                first.get_or_insert(outcome);
            }
            return first.ok_or_else(|| CardEnsureError::Permanent("empty task card".into()));
        }
    }
    ensure_single_card(pool, clients, transport, event).await
}

async fn ensure_single_card<T: TaskCardTransport>(
    pool: Option<&PgPool>,
    clients: &CardDeliveryClients,
    transport: &T,
    event: &TaskCardEvent,
) -> Result<CardEnsureOutcome, CardEnsureError> {
    let preferred = clients.for_event(event).ok_or_else(|| {
        CardEnsureError::Transient("required task surface bot is unavailable".to_string())
    })?;
    let pool = store::required_store(pool).map_err(CardEnsureError::Store)?;
    for attempt in 0..20 {
        let claim = store::claim_event(pool, event, &preferred.key)
            .await
            .map_err(CardEnsureError::Store)?;
        match claim {
            CardClaim::Existing {
                message_id,
                bot_key,
            } => {
                return Ok(CardEnsureOutcome {
                    message_id,
                    bot_key,
                    disposition: CardDisposition::Existing,
                });
            }
            CardClaim::Owned(claimed) => {
                let pending_other_monitor = event.payload.is_monitor() && claimed.monitor.is_none();
                let outcome = deliver_claim(pool, clients, transport, event, *claimed).await?;
                if pending_other_monitor {
                    continue;
                }
                return Ok(outcome);
            }
            CardClaim::Busy { .. } if attempt < 19 => {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            CardClaim::Busy { bot_key } => {
                return Err(CardEnsureError::Busy(format!(
                    "another worker owns the card lease (bot={bot_key})"
                )));
            }
        }
    }
    unreachable!("bounded card lease loop returns on its last attempt")
}

fn map_transport_error(error: TaskCardTransportError) -> CardEnsureError {
    match error {
        TaskCardTransportError::Transient(error) => CardEnsureError::Transient(error),
        TaskCardTransportError::ConfirmedMissing(error)
        | TaskCardTransportError::Permanent(error) => CardEnsureError::Permanent(error),
    }
}

fn semantic_event_key(
    task_id: Option<&str>,
    tool_use_id: Option<&str>,
    payload_fingerprint: &str,
) -> String {
    if let Some(task_id) = task_id.filter(|value| !value.trim().is_empty()) {
        return format!("task:{}", fingerprint(&[task_id]));
    }
    if let Some(tool_use_id) = tool_use_id.filter(|value| !value.trim().is_empty()) {
        return format!("tool:{}", fingerprint(&[tool_use_id]));
    }
    format!("payload:{payload_fingerprint}")
}

fn normalized_task_payload_fingerprint(
    task_id: Option<&str>,
    tool_use_id: Option<&str>,
    status: &str,
    summary: &str,
) -> String {
    let task_id = task_id.map(clean_line).unwrap_or_default();
    let tool_use_id = tool_use_id.map(clean_line).unwrap_or_default();
    let status = clean_line(status);
    let summary = clean_line(summary);
    fingerprint(&[&task_id, &tool_use_id, &status, &summary])
}

pub(super) fn stable_nonce(scope: &TaskCardScope, revision: i32) -> String {
    let digest = full_fingerprint(&[
        "task-card-nonce-v1",
        &scope.channel_id.to_string(),
        &scope.provider,
        &scope.session_key,
        &scope.event_key,
        &revision.to_string(),
    ]);
    format!("adktn{}", &digest[..20])
}

pub fn content_hash(content: &str) -> String {
    full_fingerprint(&[content])
}

fn clean_line(value: &str) -> String {
    super::tui_task_card::strip_terminal_controls(value)
        .replace(['\r', '\n'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn clean_optional(value: Option<&str>) -> Option<String> {
    value.map(clean_line).filter(|value| !value.is_empty())
}
