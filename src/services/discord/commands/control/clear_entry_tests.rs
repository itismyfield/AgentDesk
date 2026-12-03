//! `/clear` and `!clear` on a V2 queue discard its waiting and retained inputs with an exact count.
#![cfg(unix)]

use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serde_json::Value;
use serenity::{ChannelId, MessageId, UserId};

use super::super::SESSION_CLEARED_RESPONSE;
use crate::services::discord::admin_host_guard::tests::Recorder;
use crate::services::discord::host_defer_gate::tests::{map_channel, postgres};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{Data, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{
    Intervention, InterventionMode, QueuePersistenceContext,
};

const OWNER: u64 = 1;
const PROVIDER: ProviderKind = ProviderKind::OpenCode;
#[derive(Clone, Copy, Debug, PartialEq)]
enum Entry {
    Slash,
    Text,
}

/// An OpenCode runtime on PostgreSQL whose Discord REST calls land in a recorder.
struct Rig {
    api: Recorder,
    ctx: serenity::Context,
    data: Data,
    pool: sqlx::PgPool,
    db: crate::db::auto_queue::test_support::TestPostgresDb,
    gateway: tokio::task::JoinHandle<()>,
    _root: crate::config::TestRuntimeRootGuard,
}

impl Rig {
    async fn start() -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let (db, pool) = postgres().await;
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        shared.settings.write().await.owner_user_id = Some(OWNER);
        shared.settings.write().await.provider = PROVIDER;
        let api = Recorder::start().await;
        let (_, gateway_url, gateway) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let rest = format!("http://127.0.0.1:{}", api.port);
        let ctx = discord_mock::serenity_context(rest, gateway_url).await;
        let data = Data {
            shared,
            token: "clear-entry-test".into(),
            provider: PROVIDER,
        };
        Self {
            api,
            ctx,
            data,
            pool,
            db,
            gateway,
            _root: root,
        }
    }

    fn shared(&self) -> &Arc<SharedData> {
        &self.data.shared
    }

    fn persistence(&self) -> QueuePersistenceContext {
        QueuePersistenceContext::new(&PROVIDER, &self.shared().token_hash, None)
    }

    fn file(&self, channel: ChannelId, extension: &str) -> std::path::PathBuf {
        let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
        let name = format!("{}.{extension}", channel.get());
        root.join(PROVIDER.as_str())
            .join(&self.shared().token_hash)
            .join(name)
    }

    async fn key(&self, channel: ChannelId) -> String {
        let key = crate::services::discord::adk_session::build_adk_session_key;
        key(self.shared(), channel, &PROVIDER, None)
            .await
            .expect("session key")
    }

    /// A channel with a provider session, one input dequeued behind its marker, one queued
    /// behind it and an armed catch-up retry.
    async fn channel(&self, n: u64) -> ChannelId {
        let channel = ChannelId::new(1_479_671_305_340_201_000 + 1_000 * n);
        let name = format!("adk-clear-entry-{n}-{}", uuid::Uuid::new_v4().simple());
        map_channel(self.shared(), channel, &name).await;
        let mut core = self.shared().core.lock().await;
        core.sessions.get_mut(&channel).unwrap().session_id = Some("sid".into());
        drop(core);
        let stored = "INSERT INTO sessions (session_key, provider, status, claude_session_id)
                      VALUES ($1, $2, 'idle', 'sid')";
        let stored = sqlx::query(stored)
            .bind(self.key(channel).await)
            .bind(PROVIDER.as_str());
        stored
            .execute(&self.pool)
            .await
            .expect("stored provider session");
        let mailbox = self.shared().mailbox(channel);
        for (offset, author) in [(1, 7), (2, 8)] {
            let input = input(MessageId::new(channel.get() + offset), author);
            assert!(mailbox.enqueue(input, self.persistence()).await.enqueued);
        }
        let taken = mailbox.take_next_soft(self.persistence()).await;
        assert!(taken.intervention.is_some(), "the first input is dequeued");
        let arm = crate::services::discord::catch_up::retry_state::arm_catch_up_retry_for_tests;
        arm(self.shared(), channel, channel.get());
        channel
    }

    /// Runs the clear through `entry` and returns every reply it posted.
    async fn clear(&self, entry: Entry, channel: ChannelId) -> Vec<String> {
        self.api.take();
        let author = UserId::new(OWNER);
        match entry {
            Entry::Slash => {
                let run = super::super::cancel_backstop_tests::invoke_real_slash_action;
                let command = super::cmd_clear();
                let data = &self.data;
                assert!(run(&self.ctx, data, channel, author, command, "clear").await);
            }
            Entry::Text => {
                let mut message = serenity::Message::default();
                message.id = MessageId::new(channel.get() + 3);
                message.channel_id = channel;
                message.author.id = author;
                message.author.name = "clear-entry".into();
                message.content = "!clear".into();
                let handle = super::super::text_commands::handle_text_command;
                let handled = handle(&self.ctx, &message, &self.data, channel, "!clear");
                assert!(Box::pin(handled).await.expect("the text clear is handled"));
            }
        }
        let calls = self.api.take();
        if entry == Entry::Slash {
            let callback = calls
                .iter()
                .find(|call| call.contains("/callback "))
                .expect("defer callback");
            let body = callback
                .split_once(' ')
                .unwrap()
                .1
                .split_once(' ')
                .unwrap()
                .1;
            let body: Value = serde_json::from_str(body).unwrap();
            assert_eq!(
                body["type"], 5,
                "clear acknowledges before sending its result"
            );
            assert!(
                calls.iter().any(|call| call.contains("/webhooks/")),
                "the clear result follows the defer: {calls:?}"
            );
        }
        let replies = calls.into_iter().filter_map(|call| {
            let (_, body) = call.split_once(' ')?.1.split_once(' ')?;
            let body: Value = serde_json::from_str(body).ok()?;
            let content = body["content"]
                .as_str()
                .or(body["data"]["content"].as_str());
            content.map(str::to_owned)
        });
        replies.collect()
    }

    async fn finish(self) {
        self.gateway.abort();
        self.pool.close().await;
        self.db.drop().await;
    }
}

fn input(id: MessageId, author: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(author),
        author_is_bot: false,
        message_id: id,
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![id],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "queued before the clear".into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

fn v2_snapshot(channel: ChannelId) -> Value {
    let item = |offset: u64| {
        let id = channel.get() + offset;
        serde_json::json!({"author_id":7,"message_id":id,"channel_id":channel.get(),
            "queued_generation":5,"source_message_ids":[id],"text":format!("input {id}")})
    };
    let identity = |offset: u64| {
        let id = channel.get() + offset;
        serde_json::json!({"primary":id,"queued_generation":5,
            "sources":[{"message_id":id,"queued_generation":5}]})
    };
    let attempt = |offset| {
        serde_json::json!({"identity":identity(offset),"original":item(offset),
            "phase":"unknown","attempt":null,"payload":null,"confirmation_deadline_ms":null})
    };
    serde_json::json!({"version":2,"items":[item(11),item(12)],
        "head_injection":attempt(11),"retained_inputs":[{"input":attempt(13),
            "reason":{"kind":"unconfirmed"},"notice":{"kind":"unconfirmed","enqueued":false}}],
        "terminal_identities":[{"identity":identity(14),"settled_at_ms":1}],
        "admission_sequence":41,"admission_receipts":["historic-receipt"]})
}

async fn run_v2_clear(entry: Entry) {
    let rig = Rig::start().await;
    for (n, adopted) in [false, true].into_iter().enumerate() {
        let channel = rig.channel(30 + n as u64).await;
        let mailbox = rig.shared().mailbox(channel);
        let prepared = mailbox.clear(rig.persistence()).await;
        assert!(prepared.persistence.failed.is_empty());
        let path = rig.file(channel, "json");
        let before = v2_snapshot(channel);
        std::fs::write(&path, serde_json::to_vec_pretty(&before).unwrap()).unwrap();
        if adopted {
            let (_, namespace) =
                crate::services::turn_orchestrator::v2_queue(&rig.persistence(), channel).unwrap();
            mailbox.v2_adopt(path.clone(), namespace).await.unwrap();
        }

        let replies = rig.clear(entry, channel).await;

        let expected = format!("{SESSION_CLEARED_RESPONSE}\n대기 메시지 3건을 비웠어요.");
        assert_eq!(replies, [expected], "{entry:?}, live owner={adopted}");
        let after: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(after["version"], 2);
        assert_eq!(after["items"], serde_json::json!([]));
        assert_eq!(after["retained_inputs"], serde_json::json!([]));
        assert!(after["head_injection"].is_null());
        for field in ["admission_sequence", "admission_receipts"] {
            assert_eq!(
                after[field], before[field],
                "{field}: delivered history stays"
            );
        }
        assert!(
            after["terminal_identities"]
                .as_array()
                .unwrap()
                .contains(&before["terminal_identities"][0]),
            "delivered history stays"
        );
    }
    rig.finish().await;
}

#[tokio::test]
async fn slash_clear_discards_v2_queue_and_retained_with_an_exact_count_pg() {
    for entry in [Entry::Slash, Entry::Text] {
        run_v2_clear(entry).await;
    }
}
