//! Durable task-notification card authority (#4055).
//!
//! Prompt observation and terminal response delivery both converge here. A
//! semantic event owns one durable row and one stable Discord nonce; only this
//! module may create, edit, or replace its completion card.

mod card_post;
mod card_render;
mod footer_only_marker;
mod gateway;
mod inline_delivery;
mod response_chunks;
mod retired_metadata;
mod store;
mod terminal_identity;
// Background-child completions from transcript task notifications, re-imported by `tui_prompt_relay`.
#[cfg(unix)]
pub mod background_child_completion;

#[cfg(test)]
mod footer_retirement_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod inline_contract_test_support {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use poise::serenity_prelude as serenity;
    use sqlx::Row;

    use super::*;
    use crate::dispatch::test_support::DispatchPostgresTestDb;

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
        pub(super) reconciles: Mutex<Vec<(String, String, String)>>,
        pub(super) committed: Mutex<HashMap<(String, String), (u64, String)>>,
        pub(super) sequence: AtomicU64,
        pub(super) fail_next_edit: AtomicBool,
        pub(super) fail_edit_missing_once: AtomicBool,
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
        ) -> Result<(), TaskCardTransportError> {
            assert_eq!(channel_id, CHANNEL);
            self.edits.lock().unwrap().push(WireCall {
                bot: bot.key.clone(),
                content: content.to_string(),
                nonce: String::new(),
                message_id,
            });
            if self.fail_edit_missing_once.swap(false, Ordering::AcqRel) {
                return Err(TaskCardTransportError::ConfirmedMissing(
                    "404 / Discord 10008".into(),
                ));
            }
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
            self.reconciles.lock().unwrap().push((
                bot.key.clone(),
                nonce.to_string(),
                expected_hash.to_string(),
            ));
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
            CardBot::new(
                "notify",
                std::sync::Arc::new(serenity::Http::new("offline-notify")),
            ),
            CardBot::new(
                provider_bot_key(provider),
                std::sync::Arc::new(serenity::Http::new("offline-provider")),
            ),
        ])
    }

    pub fn assert_inline(call: &WireCall, provider: &str, icon: &str, text: &str) {
        assert_eq!(call.bot, provider_bot_key(provider));
        assert!(call.message_id > 0);
        assert!(call.nonce.len() <= 25);
        assert!(call.content.starts_with(&format!("-# {icon} ")), "{call:?}");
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
            EnsureIntent::Observation,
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

use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::services::agent_protocol::TaskNotificationKind;
use crate::services::session_backend::{StreamLineState, classify_task_notification_kind};

use self::card_post::deliver_card_post_claim;
use self::inline_delivery::deliver_claim;
pub(in crate::services::discord) use self::terminal_identity::footer_background_marker_session_key;
pub use gateway::{
    CardBot, CardDeliveryClients, CardPostReconcile, DiscordTaskCardTransport, TaskCardTransport,
    TaskCardTransportError,
};
#[cfg(test)]
pub(in crate::services::discord) use response_chunks::send_task_response_chunks;
pub use response_chunks::{
    DiscordResponseChunkTransport, ResponseChunkDeliveryError, claim_at_post,
    send_task_response_chunks_with_card_repair,
};
use retired_metadata::ensure_card_with_metadata;
pub(in crate::services::discord) use retired_metadata::replace_confirmed_missing_card;

use self::store::{CardClaim, ClaimedCard, StoreIntent};
pub use self::store::{
    ExistingResponseDelivery, ResponseDeliveryClaim, ResponseDeliveryClaimOutcome,
    ResponseDeliveryOwner,
};

/// Provider-normalized context retained beside terminal response text.
///
/// Only sanitized semantic fields cross the parser/sink boundary. Raw provider
/// envelopes and `agent_path` never do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskNotificationContext {
    task_id: Option<String>,
    tool_use_id: Option<String>,
    status: String,
    summary: String,
    kind: String,
    event_key: String,
}

impl TaskNotificationContext {
    pub fn from_stream_json(value: &serde_json::Value, state: &StreamLineState) -> Option<Self> {
        if value.get("type").and_then(serde_json::Value::as_str) != Some("system")
            || value.get("subtype").and_then(serde_json::Value::as_str) != Some("task_notification")
        {
            return None;
        }

        let task_id = clean_optional(value.get("task_id").and_then(serde_json::Value::as_str));
        let task_info = task_id.as_deref().and_then(|id| state.task_starts.get(id));
        let tool_use_id = ["tool_use_id", "tool-use-id", "toolUseId"]
            .into_iter()
            .find_map(|key| value.get(key).and_then(serde_json::Value::as_str))
            .and_then(|raw| clean_optional(Some(raw)))
            .or_else(|| {
                task_info
                    .and_then(|info| info.tool_use_id.clone())
                    .and_then(clean_owned)
            });
        let status = clean_line(
            value
                .get("status")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(""),
        );
        let summary = clean_line(
            value
                .get("summary")
                .or_else(|| value.get("description"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or(""),
        );
        let kind = value
            .get("task_notification_kind")
            .and_then(serde_json::Value::as_str)
            .map(clean_line)
            .filter(|kind| !kind.is_empty())
            .unwrap_or_else(|| {
                classify_task_notification_kind(value, state)
                    .as_str()
                    .to_string()
            });
        let payload_fingerprint = normalized_task_payload_fingerprint(
            task_id.as_deref(),
            tool_use_id.as_deref(),
            &status,
            &summary,
        );
        let event_key = semantic_event_key(
            task_id.as_deref(),
            tool_use_id.as_deref(),
            &payload_fingerprint,
        );

        Some(Self {
            task_id,
            tool_use_id,
            status,
            summary,
            kind,
            event_key,
        })
    }

    pub fn routing_kind(&self) -> TaskNotificationKind {
        match self.kind.as_str() {
            "subagent" => TaskNotificationKind::Subagent,
            "monitor_auto_turn" => TaskNotificationKind::MonitorAutoTurn,
            _ => TaskNotificationKind::Background,
        }
    }

    pub fn event_key(&self) -> &str {
        &self.event_key
    }

    pub(super) fn summary(&self) -> Option<&str> {
        (!self.summary.is_empty()).then_some(self.summary.as_str())
    }

    /// Mirrors the footer-only eligibility used by the card policy: background
    /// notifications need a stable task or tool identity to own a footer slot.
    /// All other terminal notifications remain card-owned.
    pub(super) fn footer_only_marker_event_key(&self) -> Option<&str> {
        (matches!(self.routing_kind(), TaskNotificationKind::Background)
            && (self.task_id.is_some() || self.tool_use_id.is_some()))
        .then_some(self.event_key())
    }

    pub fn to_event(&self, channel_id: u64, provider: &str, session_key: &str) -> TaskCardEvent {
        let note = super::tui_task_card::TaskNotification {
            task_id: self.task_id.clone(),
            tool_use_id: self.tool_use_id.clone(),
            status: clean_optional(Some(&self.status)),
            summary: clean_optional(Some(&self.summary)).map(|summary| {
                if self.kind == "monitor_auto_turn" && !summary.starts_with("Monitor event") {
                    format!("Monitor event: \"{summary}\"")
                } else {
                    summary
                }
            }),
            ..Default::default()
        };
        TaskCardEvent {
            scope: TaskCardScope::new(channel_id, provider, session_key, self.event_key.clone()),
            task_id: self.task_id.clone(),
            tool_use_id: self.tool_use_id.clone(),
            kind: self.kind.clone(),
            payload: TaskCardPayload::Task(note),
        }
    }
}

/// Keeps the same priority rule as the pre-existing kind merge while retaining
/// the complete context belonging to the winning kind.
pub fn merge_context(
    current: Option<TaskNotificationContext>,
    next: TaskNotificationContext,
) -> Option<TaskNotificationContext> {
    let priority = |kind: TaskNotificationKind| match kind {
        TaskNotificationKind::Subagent => 0,
        TaskNotificationKind::Background => 1,
        TaskNotificationKind::MonitorAutoTurn => 2,
    };
    match current {
        Some(existing) if priority(existing.routing_kind()) > priority(next.routing_kind()) => {
            Some(existing)
        }
        _ => Some(next),
    }
}

#[derive(Clone, Debug)]
pub(super) struct TaskCardScope {
    channel_id: u64,
    provider: String,
    session_key: String,
    event_key: String,
    terminal_delivery_fingerprint: Option<String>,
}

impl PartialEq for TaskCardScope {
    fn eq(&self, other: &Self) -> bool {
        self.channel_id == other.channel_id
            && self.provider == other.provider
            && self.session_key == other.session_key
            && self.event_key == other.event_key
    }
}

impl Eq for TaskCardScope {}

impl std::hash::Hash for TaskCardScope {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.channel_id.hash(state);
        self.provider.hash(state);
        self.session_key.hash(state);
        self.event_key.hash(state);
    }
}

impl TaskCardScope {
    fn new(
        channel_id: u64,
        provider: impl Into<String>,
        session_key: impl Into<String>,
        event_key: impl Into<String>,
    ) -> Self {
        Self {
            channel_id,
            provider: provider.into().trim().to_ascii_lowercase(),
            session_key: session_key.into(),
            event_key: event_key.into(),
            terminal_delivery_fingerprint: None,
        }
    }

    fn with_terminal_delivery_fingerprint(mut self, fingerprint: String) -> Self {
        self.terminal_delivery_fingerprint = Some(fingerprint);
        self
    }
}

pub fn provider_bot_key(provider: &str) -> String {
    format!("provider:{}", provider.trim().to_ascii_lowercase())
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
enum TaskCardPayload {
    Task(super::tui_task_card::TaskNotification),
    Subagent(String),
}

#[derive(Clone, Debug)]
pub struct TaskCardEvent {
    scope: TaskCardScope,
    task_id: Option<String>,
    tool_use_id: Option<String>,
    kind: String,
    payload: TaskCardPayload,
}

impl TaskCardEvent {
    /// A restored watcher can observe terminal task output without the original
    /// provider envelope. Give that turn a deterministic, sanitized card rather
    /// than waiting forever for context that can no longer arrive.
    pub(super) fn from_recovered_terminal(
        channel_id: u64,
        provider: &str,
        session_key: &str,
        kind: TaskNotificationKind,
        response_turn_key: &str,
    ) -> Self {
        let note = super::tui_task_card::TaskNotification {
            status: Some("completed".to_string()),
            summary: Some("Recovered task completion".to_string()),
            ..Default::default()
        };
        Self {
            scope: TaskCardScope::new(
                channel_id,
                provider,
                session_key,
                format!("turn:{response_turn_key}"),
            ),
            task_id: None,
            tool_use_id: None,
            kind: kind.as_str().to_string(),
            payload: TaskCardPayload::Task(note),
        }
    }

    pub fn supports_footer_deferral(&self) -> bool {
        self.task_id.is_some() || self.tool_use_id.is_some()
    }

    pub fn tool_use_id(&self) -> Option<&str> {
        self.tool_use_id.as_deref()
    }

    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub(super) fn event_key(&self) -> &str {
        &self.scope.event_key
    }

    pub(in crate::services::discord) fn with_persisted_event_key(
        mut self,
        event_key: impl Into<String>,
    ) -> Self {
        self.scope.event_key = event_key.into();
        self
    }
}

pub(in crate::services::discord) fn response_turn_key(
    user_msg_id: u64,
    started_at: &str,
    turn_start_offset: Option<u64>,
) -> String {
    full_fingerprint(&[
        "task-response-turn-v1",
        &user_msg_id.to_string(),
        started_at,
        &turn_start_offset
            .map(|offset| offset.to_string())
            .unwrap_or_else(|| "legacy-none".to_string()),
    ])
}

pub fn fallback_response_turn_key(
    channel_id: u64,
    provider: &str,
    session_key: &str,
    end_offset: u64,
    response: &str,
) -> String {
    full_fingerprint(&[
        "task-response-recovered-v1",
        &channel_id.to_string(),
        &provider.trim().to_ascii_lowercase(),
        session_key,
        &end_offset.to_string(),
        &full_fingerprint(&[response]),
    ])
}

#[allow(clippy::too_many_arguments)]
pub fn durable_response_turn_key(
    channel_id: u64,
    provider: &str,
    session_key: &str,
    user_msg_id: u64,
    started_at: &str,
    turn_start_offset: Option<u64>,
    end_offset: u64,
    response: &str,
) -> String {
    if user_msg_id != 0 || (!started_at.trim().is_empty() && turn_start_offset.is_some()) {
        response_turn_key(user_msg_id, started_at, turn_start_offset)
    } else {
        fallback_response_turn_key(channel_id, provider, session_key, end_offset, response)
    }
}

/// Discord only reconciles duplicate creates when every retry reuses the same
/// nonce. Bind each physical reply chunk to the durable response turn and its
/// stable chunk index so sink/watcher takeover cannot create a second copy.
pub(in crate::services::discord) fn response_chunk_nonce(
    response_turn_key: &str,
    chunk_index: usize,
) -> String {
    response_chunk_nonce_for_generation(response_turn_key, 1, chunk_index)
}

pub(in crate::services::discord) fn response_chunk_nonce_for_generation(
    response_turn_key: &str,
    response_generation: i32,
    chunk_index: usize,
) -> String {
    let digest = full_fingerprint(&[
        "task-response-chunk-nonce-v2",
        response_turn_key,
        &response_generation.to_string(),
        &chunk_index.to_string(),
    ]);
    format!("adktr{}", &digest[..20])
}

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
pub async fn claim_task_response_delivery(
    pool: Option<&PgPool>,
    channel_id: u64,
    provider: &str,
    session_key: &str,
    event_key: &str,
    response_turn_key: &str,
    card_message_id: u64,
    owner: ResponseDeliveryOwner,
) -> Result<ResponseDeliveryClaimOutcome, String> {
    claim_task_response_delivery_with_recovery_key(
        pool,
        channel_id,
        provider,
        session_key,
        event_key,
        response_turn_key,
        // A self-alias makes the recovery-key uniqueness constraint symmetric:
        // if a watcher persists its fallback/content key first, a later sink
        // frame-key claim with that fallback alias conflicts onto the same row
        // instead of creating a second delivery authority.
        Some(response_turn_key),
        card_message_id,
        owner,
    )
    .await
}

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
pub(in crate::services::discord) async fn claim_task_response_delivery_with_recovery_key(
    pool: Option<&PgPool>,
    channel_id: u64,
    provider: &str,
    session_key: &str,
    event_key: &str,
    response_turn_key: &str,
    recovery_turn_key: Option<&str>,
    card_message_id: u64,
    owner: ResponseDeliveryOwner,
) -> Result<ResponseDeliveryClaimOutcome, String> {
    claim_task_response_delivery_with_recovery_key_and_started_at(
        pool,
        channel_id,
        provider,
        session_key,
        event_key,
        response_turn_key,
        recovery_turn_key,
        None,
        None,
        None,
        card_message_id,
        owner,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn claim_task_response_delivery_with_recovery_key_and_started_at(
    pool: Option<&PgPool>,
    channel_id: u64,
    provider: &str,
    session_key: &str,
    event_key: &str,
    response_turn_key: &str,
    recovery_turn_key: Option<&str>,
    turn_started_at: Option<&str>,
    turn_start_offset: Option<u64>,
    turn_end_offset: Option<u64>,
    card_message_id: u64,
    owner: ResponseDeliveryOwner,
) -> Result<ResponseDeliveryClaimOutcome, String> {
    let scope = TaskCardScope::new(channel_id, provider, session_key, event_key);
    store::claim_response_delivery(
        pool,
        &scope,
        response_turn_key,
        recovery_turn_key,
        turn_started_at,
        turn_start_offset,
        turn_end_offset,
        card_message_id,
        owner,
    )
    .await
}

pub async fn claim_existing_task_response_delivery(
    pool: Option<&PgPool>,
    channel_id: u64,
    provider: &str,
    session_key: &str,
    response_turn_key: &str,
    owner: ResponseDeliveryOwner,
) -> Result<Option<ExistingResponseDelivery>, String> {
    let lookup_scope = TaskCardScope::new(channel_id, provider, session_key, "lookup-only");
    store::claim_existing_response_delivery(pool, &lookup_scope, response_turn_key, owner).await
}

pub async fn mark_task_response_delivered(
    pool: Option<&PgPool>,
    claim: &ResponseDeliveryClaim,
) -> Result<(), String> {
    store::mark_response_delivered(pool, claim).await
}

pub(in crate::services::discord) async fn mark_task_response_sent(
    pool: Option<&PgPool>,
    claim: &ResponseDeliveryClaim,
) -> Result<(), String> {
    store::mark_response_sent(pool, claim).await
}

pub async fn rebind_task_response_card(
    pool: Option<&PgPool>,
    claim: &ResponseDeliveryClaim,
    replacement_card_message_id: u64,
) -> Result<ResponseDeliveryClaim, String> {
    store::rebind_response_card(pool, claim, replacement_card_message_id).await
}

const RESPONSE_COMMIT_ATTEMPTS: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskResponseCommitOutcome {
    Delivered,
    SentButUncommitted { error: String },
}

pub async fn record_task_response_sent_bounded(
    pool: Option<&PgPool>,
    claim: &ResponseDeliveryClaim,
) -> Result<(), String> {
    let mut last_error = String::new();
    for attempt in 0..RESPONSE_COMMIT_ATTEMPTS {
        match mark_task_response_sent(pool, claim).await {
            Ok(()) => return Ok(()),
            Err(error) => last_error = error,
        }
        if attempt + 1 < RESPONSE_COMMIT_ATTEMPTS {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }
    Err(format!(
        "task response POST succeeded but sent-state CAS failed after {RESPONSE_COMMIT_ATTEMPTS} attempts: {last_error}"
    ))
}

pub async fn commit_task_response_delivered_bounded(
    pool: Option<&PgPool>,
    claim: &ResponseDeliveryClaim,
) -> TaskResponseCommitOutcome {
    let mut last_error = String::new();
    for attempt in 0..RESPONSE_COMMIT_ATTEMPTS {
        match mark_task_response_delivered(pool, claim).await {
            Ok(()) => return TaskResponseCommitOutcome::Delivered,
            Err(error) => last_error = error,
        }
        if attempt + 1 < RESPONSE_COMMIT_ATTEMPTS {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }
    TaskResponseCommitOutcome::SentButUncommitted {
        error: format!(
            "final delivered-state CAS failed after {RESPONSE_COMMIT_ATTEMPTS} attempts: {last_error}"
        ),
    }
}

#[cfg(test)]
fn force_task_response_delivered_failures(claim: &ResponseDeliveryClaim, attempts: usize) {
    store::force_response_deliver_failures(claim, attempts);
}

pub async fn renew_task_response_delivery(
    pool: Option<&PgPool>,
    claim: &ResponseDeliveryClaim,
) -> Result<(), String> {
    store::renew_response_delivery(pool, claim).await
}

pub struct TaskResponseDeliveryHeartbeat {
    task: Option<tokio::task::JoinHandle<()>>,
}

impl TaskResponseDeliveryHeartbeat {
    pub fn stop(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for TaskResponseDeliveryHeartbeat {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

pub fn task_response_delivery_heartbeat(
    pool: Option<&PgPool>,
    claim: Option<&ResponseDeliveryClaim>,
) -> TaskResponseDeliveryHeartbeat {
    let task = pool.cloned().zip(claim.cloned()).map(|(pool, claim)| {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
            interval.tick().await;
            loop {
                interval.tick().await;
                if let Err(error) = store::renew_response_delivery(Some(&pool), &claim).await {
                    tracing::warn!(
                        error = %error,
                        "task response delivery heartbeat lost exact claim ownership"
                    );
                    break;
                }
            }
        })
    });
    TaskResponseDeliveryHeartbeat { task }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnsureIntent {
    Observation,
    Promotion,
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

pub async fn record_footer_only(
    pool: Option<&PgPool>,
    event: &TaskCardEvent,
) -> Result<(), CardEnsureError> {
    let content = event.payload.render(1);
    store::record_footer_only(pool, &event.scope, &content, &content_hash(&content))
        .await
        .map_err(CardEnsureError::Store)
}

pub async fn ensure_card<T: TaskCardTransport>(
    pool: Option<&PgPool>,
    clients: &CardDeliveryClients,
    transport: &T,
    event: &TaskCardEvent,
    intent: EnsureIntent,
) -> Result<CardEnsureOutcome, CardEnsureError> {
    ensure_card_with_metadata(pool, clients, transport, event, intent, None).await
}

pub async fn ensure_card_with_shared(
    shared: &super::SharedData,
    clients: &CardDeliveryClients,
    transport: &impl TaskCardTransport,
    event: &TaskCardEvent,
    intent: EnsureIntent,
) -> Result<CardEnsureOutcome, CardEnsureError> {
    ensure_card_with_metadata(
        shared.pg_pool.as_ref(),
        clients,
        transport,
        event,
        intent,
        None,
    )
    .await
}

async fn ensure_card_with_metadata_inner<T: TaskCardTransport>(
    pool: Option<&PgPool>,
    clients: &CardDeliveryClients,
    transport: &T,
    event: &TaskCardEvent,
    intent: EnsureIntent,
    metadata: Option<&super::completion_footer_metadata::CompletionFooterMetadata>,
) -> Result<CardEnsureOutcome, CardEnsureError> {
    let restored;
    let event = if intent == EnsureIntent::Promotion {
        restored = store::restore_completion_event(pool, event)
            .await
            .map_err(CardEnsureError::Store)?;
        &restored
    } else {
        event
    };
    let preferred = clients.for_event(event).ok_or_else(|| {
        CardEnsureError::Transient("required task surface bot is unavailable".to_string())
    })?;
    for attempt in 0..20 {
        let claim = store::claim_event(
            pool,
            event,
            &preferred.key,
            match intent {
                EnsureIntent::Observation => StoreIntent::Observation,
                EnsureIntent::Promotion => StoreIntent::Promotion,
            },
            metadata,
        )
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
                let pending_other_monitor = event.payload.is_monitor()
                    && intent == EnsureIntent::Observation
                    && claimed.monitor.is_none();
                let outcome =
                    deliver_claim(pool, clients, transport, event, intent, *claimed, metadata)
                        .await?;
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

/// Replace a task card only after Discord authoritatively rejects it as a
/// required response reference. The old message id is an exact CAS input: a
/// concurrent worker that already installed a replacement returns that card
/// instead of issuing another POST.
async fn replace_confirmed_missing_card_inner<T: TaskCardTransport>(
    pool: Option<&PgPool>,
    clients: &CardDeliveryClients,
    transport: &T,
    event: &TaskCardEvent,
    missing_message_id: u64,
) -> Result<CardEnsureOutcome, CardEnsureError> {
    for attempt in 0..20 {
        let claim = store::claim_missing_card_replacement_without_metadata(
            pool,
            &event.scope,
            missing_message_id,
            &event.payload,
        )
        .await
        .map_err(CardEnsureError::Store)?;
        match claim {
            store::MissingCardReplacementClaim::Existing {
                message_id,
                bot_key,
            } => {
                return Ok(CardEnsureOutcome {
                    message_id,
                    bot_key,
                    disposition: CardDisposition::Replaced,
                });
            }
            store::MissingCardReplacementClaim::Busy { bot_key } if attempt < 19 => {
                let _ = bot_key;
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            store::MissingCardReplacementClaim::Busy { bot_key } => {
                return Err(CardEnsureError::Busy(format!(
                    "another worker owns the missing-card replacement lease (bot={bot_key})"
                )));
            }
            store::MissingCardReplacementClaim::Owned(claimed) => {
                let mut claimed = *claimed;
                if event.payload.is_monitor() {
                    claimed.monitor = Some(store::monitor::Observation {
                        payload: event.payload.monitor_fingerprint(),
                        source: event.scope.terminal_delivery_fingerprint.clone(),
                    });
                }
                if inline_delivery::needs_reconciliation(event, clients, &claimed) {
                    return inline_delivery::reconcile_legacy(pool, clients, transport, &claimed)
                        .await;
                }
                let Some(bot) = clients.by_key(&claimed.bot_key) else {
                    let error = format!(
                        "the replacement card's pinned bot {} is unavailable",
                        claimed.bot_key
                    );
                    store::mark_post_failure(pool, &claimed, &error)
                        .await
                        .map_err(CardEnsureError::Store)?;
                    return Err(CardEnsureError::Permanent(error));
                };
                let content = claimed.rendered_content.clone();
                let hash = content_hash(&content);
                let message_id =
                    deliver_card_post_claim(pool, transport, bot, &claimed, &content, &hash)
                        .await?;
                return Ok(CardEnsureOutcome {
                    message_id,
                    bot_key: claimed.bot_key,
                    disposition: CardDisposition::Replaced,
                });
            }
        }
    }
    unreachable!("bounded missing-card replacement loop returns on its last attempt")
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

fn content_hash(content: &str) -> String {
    full_fingerprint(&[content])
}

fn fingerprint(parts: &[&str]) -> String {
    full_fingerprint(parts).chars().take(16).collect()
}

fn full_fingerprint(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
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

fn clean_owned(value: String) -> Option<String> {
    clean_optional(Some(&value))
}
