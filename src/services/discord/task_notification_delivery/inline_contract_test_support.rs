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
