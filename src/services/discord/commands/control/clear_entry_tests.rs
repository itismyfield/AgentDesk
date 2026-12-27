#![cfg(unix)]

use crate::services::discord::health::test_support::queued_for_process;
use crate::services::session_host;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use poise::serenity_prelude as serenity;
use serde_json::Value;
use serenity::{ChannelId, MessageId, UserId};

use super::super::SESSION_CLEARED_RESPONSE;
use super::clear_persist_failure_tests::fail_queue_writes;
use super::clear_persist_failure_tests::{Trap, trap_boundary_writes};
use crate::services::discord::admin_host_guard::tests::Recorder;
use crate::services::discord::host_defer_gate::tests::{map_channel, postgres};
use crate::services::discord::runtime_store::rename_fault;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{Data, SharedData};
use crate::services::provider::cancel_token_cleanup::authority::TmuxBinding;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::test_support::admit_v2_fixture;
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, Intervention, QueuePersistenceContext,
    registry_purge::MailboxPurgeOutcome,
};

const OWNER: u64 = 1;
const PROVIDER: ProviderKind = ProviderKind::Antigravity;
const FAILED: &str = "⚠️ 일부 저장을 한 번 재시도했지만 완료하지 못했어요. 재시작 후 버린 메시지나 이전 세션이 복원될 수 있어요.";
const LANDED: &str = "⚠️ 일부 저장이 처음에 실패했지만 재시도로 완료했어요.";
const STOP: &str = "⚠️ 실행 중이던 턴의 종료를 확인하지 못했어요.";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Entry {
    Slash,
    Text,
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Clean,
    CorruptMarker,
    CorruptSnapshot,
    UnreadableSnapshot,
    ExternalMeta,
    Publish(usize),
    Boundary(Trap),
    ActiveMarker(&'static str),
}

impl Fault {
    fn warning(self) -> Option<&'static str> {
        match self {
            Self::Publish(1) => Some(LANDED),
            Self::Boundary(Trap::First) => Some(LANDED),
            Self::Publish(_) | Self::Boundary(_) => Some(FAILED),
            Self::UnreadableSnapshot | Self::CorruptSnapshot | Self::ExternalMeta => Some(FAILED),
            Self::ActiveMarker("herdr_core") => None,
            Self::ActiveMarker(_) => Some(STOP),
            Self::Clean | Self::CorruptMarker => None,
        }
    }
}

const FAULTS: [Fault; 12] = [
    Fault::Clean,
    Fault::CorruptMarker,
    Fault::CorruptSnapshot,
    Fault::UnreadableSnapshot,
    Fault::ExternalMeta,
    Fault::Publish(1),
    Fault::Publish(2),
    Fault::Boundary(Trap::First),
    Fault::Boundary(Trap::Every),
    Fault::ActiveMarker("unknown"),
    Fault::ActiveMarker("tmux"),
    Fault::ActiveMarker("herdr_core"),
];

struct Rig {
    api: Recorder,
    ctx: serenity::Context,
    data: Data,
    pool: sqlx::PgPool,
    db: crate::db::test_postgres_db::TestPostgresDb,
    gateway: tokio::task::JoinHandle<()>,
    faults: std::sync::Mutex<Vec<Box<dyn std::any::Any + Send>>>,
    _root: crate::config::TestRuntimeRootGuard,
}

impl Rig {
    async fn start() -> Self {
        Self::start_with_api(Recorder::start().await, PROVIDER).await
    }

    async fn start_with_api(api: Recorder, provider: ProviderKind) -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let (db, pool) = postgres().await;
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        shared.settings.write().await.owner_user_id = Some(OWNER);
        shared.settings.write().await.provider = provider.clone();
        let (_, gateway_url, gateway) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let rest = format!("http://127.0.0.1:{}", api.port);
        let ctx = discord_mock::serenity_context(rest, gateway_url).await;
        let data = Data {
            shared,
            token: "clear-entry-test".into(),
            provider,
        };
        Self {
            api,
            ctx,
            data,
            pool,
            db,
            gateway,
            faults: Default::default(),
            _root: root,
        }
    }

    fn shared(&self) -> &Arc<SharedData> {
        &self.data.shared
    }

    fn persistence(&self) -> QueuePersistenceContext {
        QueuePersistenceContext::new(&self.data.provider, &self.shared().token_hash, None)
    }

    fn file(&self, channel: ChannelId, extension: &str) -> std::path::PathBuf {
        let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
        let name = format!("{}.{extension}", channel.get());
        root.join(self.data.provider.as_str())
            .join(&self.shared().token_hash)
            .join(name)
    }

    async fn key(&self, channel: ChannelId) -> String {
        let key = crate::services::discord::adk_session::build_adk_session_key;
        key(self.shared(), channel, &self.data.provider, None)
            .await
            .expect("session key")
    }

    async fn stored_selector(&self, channel: ChannelId) -> Option<String> {
        let query = "SELECT claude_session_id FROM sessions WHERE session_key = $1";
        let query = sqlx::query_scalar::<_, Option<String>>(query).bind(self.key(channel).await);
        query.fetch_one(&self.pool).await.expect("stored selector")
    }

    async fn channel(&self, n: u64, fault: Fault) -> (ChannelId, Option<Arc<CancelToken>>) {
        let channel = ChannelId::new(1_479_671_304_258_000_000 + 1_000 * n);
        let name = format!("adk-clear-entry-{n}-{}", uuid::Uuid::new_v4().simple());
        map_channel(self.shared(), channel, &name).await;
        let mut core = self.shared().core.lock().await;
        core.sessions.get_mut(&channel).unwrap().session_id = Some("sid".into());
        drop(core);
        let stored = "INSERT INTO sessions (session_key, provider, status, claude_session_id)
                      VALUES ($1, $2, 'idle', 'sid')";
        let stored = sqlx::query(stored)
            .bind(self.key(channel).await)
            .bind(self.data.provider.as_str());
        stored
            .execute(&self.pool)
            .await
            .expect("stored provider session");
        let mut token = None;
        if let Fault::ActiveMarker(kind) = fault {
            let active = Arc::new(CancelToken::new());
            let name = format!("adk-clear-entry-{kind}-{n}");
            let marker = session_host::session_temp_path(&name, "host_kind");
            std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(marker, kind).unwrap();
            *active.tmux_binding.lock().unwrap() = Some(TmuxBinding::NameOnly { name: name });
            let owner = UserId::new(OWNER);
            let start = crate::services::discord::mailbox_try_start_turn;
            let id = MessageId::new(channel.get() + 4);
            assert!(start(self.shared(), channel, active.clone(), owner, id).await);
            crate::services::discord::increment_global_active(self.shared(), "other channel");
            crate::services::discord::increment_global_active(self.shared(), "cleared turn");
            token = Some(active);
        }
        let mailbox = self.shared().mailbox(channel);
        for (offset, author) in [(1, 7), (2, 8)] {
            let input = input(MessageId::new(channel.get() + offset), author);
            admit_v2_fixture(&mailbox, channel, input, &self.persistence())
                .await
                .unwrap();
        }
        if token.is_none() {
            mailbox
                .v2_reserve_head_for_tests("clear-starting", false)
                .await
                .unwrap();
        }
        let arm = crate::services::discord::catch_up::retry_state::arm_catch_up_retry_for_tests;
        arm(self.shared(), channel, channel.get());
        let (queue, marker) = (self.file(channel, "json"), self.file(channel, "dispatch"));
        match fault {
            Fault::CorruptMarker => std::fs::write(&marker, "{").unwrap(),
            Fault::CorruptSnapshot => std::fs::write(&queue, "{not json").unwrap(),
            Fault::UnreadableSnapshot => {
                std::fs::remove_file(&queue).unwrap();
                std::fs::create_dir(&queue).unwrap();
            }
            Fault::ExternalMeta => {
                let record = r#"{"version":2,"items":[],"terminal_identities":[{"primary":5,
                    "queued_generation":1,"sources":[{"message_id":5,"queued_generation":1}]}]}"#;
                std::fs::write(&queue, record).unwrap();
            }
            Fault::Publish(times) => {
                let fault: Box<dyn std::any::Any + Send> = if times == 1 {
                    Box::new(rename_fault::Armed::new(&queue))
                } else {
                    let token = &self.shared().token_hash;
                    Box::new(fail_queue_writes(&self.data.provider, token, channel))
                };
                self.faults.lock().unwrap().push(fault);
            }
            Fault::Boundary(trap) => trap_boundary_writes(&self.pool, trap).await,
            Fault::Clean | Fault::ActiveMarker(_) => {}
        }
        (channel, token)
    }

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
        text: "queued before the clear".into(),
        ..queued_for_process(id.get())
    }
}

async fn run_matrix(entry: Entry) {
    let rig = Rig::start().await;
    for (n, fault) in FAULTS.into_iter().enumerate() {
        let case = format!("{entry:?}/{fault:?}");
        let (channel, token) = rig.channel(n as u64, fault).await;

        let replies = rig.clear(entry, channel).await;

        let failed_queue = matches!(
            fault,
            Fault::CorruptMarker
                | Fault::CorruptSnapshot
                | Fault::UnreadableSnapshot
                | Fault::ExternalMeta
                | Fault::Publish(2)
        );
        assert_eq!(replies.len(), 1, "{case}: {replies:?}");
        if failed_queue {
            assert!(
                !replies[0].contains("대기 메시지 2건을 비웠어요."),
                "{case}: no false clear count {replies:?}"
            );
            let live = rig.shared().mailbox(channel).snapshot().await;
            assert!(
                live.v2_queue.is_some_and(|(_, held)| held),
                "{case}: V2 custody retained"
            );
            if let Fault::CorruptMarker = fault {
                assert_eq!(std::fs::read(rig.file(channel, "dispatch")).unwrap(), b"{");
            }
            if let Fault::CorruptSnapshot = fault {
                assert_eq!(
                    std::fs::read(rig.file(channel, "json")).unwrap(),
                    b"{not json"
                );
            }
            if let Fault::UnreadableSnapshot = fault {
                assert!(rig.file(channel, "json").is_dir());
            }
            if let Fault::ExternalMeta = fault {
                let kept: Value =
                    serde_json::from_slice(&std::fs::read(rig.file(channel, "json")).unwrap())
                        .unwrap();
                assert_eq!(kept["terminal_identities"][0]["primary"], 5);
            }
        } else {
            let notice = format!("{SESSION_CLEARED_RESPONSE}\n대기 메시지 2건을 비웠어요.");
            let expected = match fault.warning() {
                Some(warning) => format!("{notice}\n{warning}"),
                None => notice,
            };
            assert_eq!(replies, [expected], "{case}");
            let shared = rig.shared();
            let live = shared.mailbox(channel).snapshot().await;
            assert!(
                live.v2_queue.is_some_and(|(depth, _)| depth == 0),
                "{case}: queue"
            );
            assert!(live.cancel_token.is_none(), "{case}: active anchor");
            assert!(
                !shared.catch_up_retry_pending.contains_key(&channel),
                "{case}: retry"
            );
            assert!(shared.last_message_ids.get(&channel).map(|id| *id) >= Some(channel.get() + 2));
            let core = shared.core.lock().await;
            assert_eq!(
                (
                    core.sessions[&channel].session_id.as_deref(),
                    core.sessions[&channel].cleared
                ),
                (None, true)
            );
            drop(core);
            assert_eq!(rig.stored_selector(channel).await, None);
            if let Some(token) = token {
                assert!(token.cancelled.load(Ordering::SeqCst));
                assert_eq!(shared.restart.global_active.load(Ordering::SeqCst), 1);
                shared.restart.global_active.store(0, Ordering::SeqCst);
            }
            assert_eq!(
                shared.mailboxes.remove_idle_entry(channel).await,
                MailboxPurgeOutcome::Removed
            );
            let successor = shared.mailbox(channel);
            successor
                .v2_ensure_channel(&rig.persistence(), channel)
                .await
                .unwrap();
            assert_eq!(
                successor.snapshot().await.v2_queue.map(|(depth, _)| depth),
                Some(0)
            );
            admit_v2_fixture(
                &successor,
                channel,
                input(MessageId::new(channel.get() + 5), 7),
                &rig.persistence(),
            )
            .await
            .unwrap();
            let restart = ChannelMailboxRegistry::default().handle(channel);
            let (path, namespace) =
                crate::services::turn_orchestrator::v2_queue(&rig.persistence(), channel).unwrap();
            restart.v2_adopt(path, namespace).await.unwrap();
            let ids = restart
                .v2_request(|slot| {
                    Ok(slot
                        .as_ref()
                        .unwrap()
                        .snapshot
                        .items
                        .iter()
                        .map(|item| item.message_id)
                        .collect::<Vec<_>>())
                })
                .await
                .unwrap();
            assert_eq!(ids, [channel.get() + 5], "{case}: no resurrection");
        }
        if let Fault::Boundary(_) = fault {
            trap_boundary_writes(&rig.pool, Trap::Off).await;
        }
    }
    rig.finish().await;
}

#[tokio::test]
async fn slash_clear_commits_and_warns_once_whatever_fails_pg() {
    for entry in [Entry::Slash, Entry::Text] {
        run_matrix(entry).await;
    }
}

#[tokio::test]
async fn discord_clear_audits_verified_actor_once_pg() {
    use crate::test_support::wait::{WAIT_CAP, await_within};

    await_within(
        async {
            let rig = Rig::start().await;
            let text_author = UserId::new(42);
            rig.shared()
                .settings
                .write()
                .await
                .allowed_user_ids
                .push(text_author.get());

            let (slash_channel, _) = rig.channel(40, Fault::Publish(1)).await;
            let session_key = rig.key(slash_channel).await;
            assert_eq!(rig.clear(Entry::Slash, slash_channel).await.len(), 1);

            let text_channel = ChannelId::new(slash_channel.get() + 1_000);
            let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
            let provider = rig.data.provider.as_str();
            crate::config_live_reload::install(
                serde_json::from_value(serde_json::json!({
                    "server": {},
                    "agents": [{"id": "clear-entry", "name": "Clear", "provider": provider,
                        "channels": {(provider): {"id": text_channel.to_string()}}}]
                }))
                .unwrap(),
            );
            for (offset, author) in [(1, UserId::new(43)), (2, text_author)] {
                let mut message =
                    discord_mock::user_message(text_channel.get() + offset, "  !clear  ");
                message.channel_id = text_channel;
                message.author.id = author;
                let event = serenity::FullEvent::Message {
                    new_message: message,
                };
                let handle = crate::services::discord::router::handle_event;
                Box::pin(handle(&rig.ctx, &event, &rig.data))
                    .await
                    .expect("route the text clear");
                let replies = rig.api.take();
                let replies = replies.iter().filter(|call| call.starts_with("POST "));
                assert_eq!(replies.count(), usize::from(author == text_author));
            }
            drop(live);

            let rows: Vec<(String, String, String, Option<Value>)> = sqlx::query_as(
                "SELECT entity_type, entity_id, actor, to_jsonb(audit_logs)->'detail'
                 FROM audit_logs WHERE action = 'reset' ORDER BY id",
            )
            .fetch_all(&rig.pool)
            .await
            .expect("read clear audit rows");
            rig.finish().await;

            assert_eq!(rows.len(), 2, "one reset row per Discord clear");
            assert_eq!(
                rows,
                [
                    (
                        "session".into(),
                        session_key,
                        OWNER.to_string(),
                        Some(serde_json::json!({
                            "channel_id": slash_channel.get().to_string(),
                            "command": "/clear",
                            "outcome": "cleared",
                        })),
                    ),
                    (
                        "channel".into(),
                        text_channel.get().to_string(),
                        text_author.get().to_string(),
                        Some(serde_json::json!({
                            "channel_id": text_channel.get().to_string(),
                            "command": "!clear",
                            "outcome": "partial",
                        })),
                    ),
                ],
                "verified actors and fixed detail without message bodies or tokens",
            );
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn clear_audit_recovers_original_actor_without_repeating_clear_pg() {
    let rig = Rig::start().await;
    let (channel, _) = rig.channel(41, Fault::Clean).await;
    let session_key = rig.key(channel).await;
    sqlx::raw_sql(
        "CREATE SEQUENCE clear_final_attempt;
         CREATE FUNCTION reject_first_clear_finalization() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.action = 'reset' AND NEW.detail->>'outcome' = 'cleared'
                 AND nextval('clear_final_attempt') <= 2 THEN
                 RAISE EXCEPTION 'clear pending finalization failed';
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER reject_first_clear_finalization BEFORE UPDATE ON audit_logs
             FOR EACH ROW EXECUTE FUNCTION reject_first_clear_finalization();",
    )
    .execute(&rig.pool)
    .await
    .unwrap();

    let replies = rig.clear(Entry::Slash, channel).await;
    assert_eq!(replies.len(), 1);
    assert!(replies[0].starts_with(SESSION_CLEARED_RESPONSE));
    assert_eq!(rig.stored_selector(channel).await, None);
    let fresh = input(MessageId::new(channel.get() + 5), 7);
    assert!(
        admit_v2_fixture(
            &rig.shared().mailbox(channel),
            channel,
            fresh,
            &rig.persistence()
        )
        .await
        .is_ok()
    );

    rig.pool.close().await;
    let restarted =
        crate::db::postgres::connect_test_pool(&rig.db.database_url, "clear audit recovery")
            .await
            .unwrap();
    crate::db::discord_audit::publish_pending(crate::config::runtime_root, &restarted, None)
        .await
        .unwrap();
    crate::db::discord_audit::publish_pending(crate::config::runtime_root, &restarted, None)
        .await
        .unwrap();
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT entity_type, entity_id, actor, detail->>'outcome' FROM audit_logs WHERE action = 'reset'",
    )
    .fetch_all(&restarted)
    .await
    .unwrap();
    restarted.close().await;
    let mailbox = ChannelMailboxRegistry::default().handle(channel);
    mailbox
        .v2_ensure_channel(&rig.persistence(), channel)
        .await
        .unwrap();
    assert_eq!(
        mailbox
            .snapshot()
            .await
            .v2_queue
            .map_or(0, |(depth, _)| depth),
        1
    );
    rig.finish().await;

    assert_eq!(
        rows,
        [(
            "session".into(),
            session_key,
            OWNER.to_string(),
            "cleared".into()
        )],
    );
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
    let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
    for (n, adopted) in [false, true].into_iter().enumerate() {
        let (channel, _) = rig.channel(30 + n as u64, Fault::Clean).await;
        let mailbox = rig.shared().mailbox(channel);
        let prepared = mailbox.clear(rig.persistence()).await;
        assert!(prepared.persistence.failed.is_empty());
        mailbox
            .v2_request(|slot| {
                *slot = None;
                Ok(())
            })
            .await
            .unwrap();
        let path = rig.file(channel, "json");
        let before = v2_snapshot(channel);
        std::fs::write(&path, serde_json::to_vec_pretty(&before).unwrap()).unwrap();
        if adopted {
            let (_, namespace) =
                crate::services::turn_orchestrator::v2_queue(&rig.persistence(), channel).unwrap();
            mailbox.v2_adopt(path.clone(), namespace).await.unwrap();
        }

        let replies = rig.clear(entry, channel).await;

        let expected = format!(
            "{SESSION_CLEARED_RESPONSE}\n대기 메시지 2건을 비웠어요.\n⚠️ 이전 세션 프로세스의 종료를 확인하지 못했어요."
        );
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

mod safety_refusal_choice {
    use super::*;
    use crate::services::discord::safety_refusal_card::refused;
    use crate::services::provider_hosting::ForcedHosting;
    use std::sync::atomic::AtomicU64;

    static WOKEN: AtomicU64 = AtomicU64::new(0);

    fn body(call: &str) -> Value {
        serde_json::from_str(call.splitn(3, ' ').nth(2).unwrap()).unwrap()
    }

    async fn card(rig: &Rig, channel: ChannelId) -> [String; 2] {
        rig.api.take();
        for key in ["first", "first", "second", "third"] {
            if let Some(post) = refused(channel.get(), key, Some(rig.api.http.clone())) {
                post.await.unwrap();
            }
            if key == "first" {
                assert!(rig.api.take().is_empty());
            }
        }
        let mut calls = rig.api.take();
        calls.retain(|call| call.starts_with("POST "));
        let [call] = calls.as_slice() else {
            panic!("one card: {calls:?}")
        };
        assert!(call.contains(&format!("/channels/{channel}/")));
        let message = body(call);
        assert_eq!(message["flags"].as_u64().unwrap_or(0) & 32768, 32768);
        assert!(message.get("content").is_none());
        let container = &message["components"][0];
        assert_eq!(container["type"], 17);
        let parts = &container["components"];
        assert_eq!(parts[0]["type"], 10);
        assert_eq!(parts[1]["type"], 1);
        let buttons = &parts[1]["components"];
        [0, 1].map(|at| buttons[at]["custom_id"].as_str().unwrap().to_owned())
    }

    async fn click(rig: &Rig, channel: ChannelId, custom_id: &str, user: u64) -> String {
        let mut message = discord_mock::user_message(900_001, "card");
        message.channel_id = channel;
        let mut actor = message.author.clone();
        actor.id = UserId::new(user);
        let component = serde_json::from_value(serde_json::json!({
            "id":"940487400000042", "application_id":"940487400000003",
            "data":{"custom_id":custom_id, "component_type":2},
            "guild_id":message.guild_id, "channel_id":channel.to_string(),
            "token":"test-token", "version":1, "message":message,
            "locale":"ko", "entitlements":[], "attachment_size_limit":10485760, "user":actor
        }))
        .unwrap();
        let interaction = serenity::Interaction::Component(component);
        let event = serenity::FullEvent::InteractionCreate { interaction };
        let application = serenity::ApplicationId::new(discord_mock::BOT_ID);
        rig.ctx.http.set_application_id(application);
        rig.api.take();
        let handled = crate::services::discord::router::handle_event(&rig.ctx, &event, &rig.data);
        Box::pin(handled).await.unwrap();
        let calls = rig.api.take();
        let reply = calls.iter().find(|call| call.contains("/webhooks/"));
        let response = body(reply.expect("reply"))["content"]
            .as_str()
            .unwrap()
            .to_owned();
        let edit = calls.iter().find(|call| {
            call.starts_with("PATCH ")
                && call.contains(&format!("/channels/{channel}/messages/900001 "))
        });
        if user == OWNER && !response.contains("만료") {
            let message = body(edit.expect("retired card"));
            assert_eq!(message["flags"], 32768 | 4);
            let container = &message["components"][0];
            assert_eq!(container["type"], 17);
            let parts = container["components"].as_array().unwrap();
            assert_eq!(parts.len(), 1);
            assert_eq!(parts[0]["type"], 10);
        } else {
            assert!(edit.is_none());
        }
        response
    }

    async fn queued(rig: &Rig, channel: ChannelId) -> usize {
        let snapshot = rig.shared().mailbox(channel).snapshot().await;
        snapshot.v2_queue.map_or(0, |(depth, _)| depth)
    }

    #[tokio::test]
    async fn owner_choice_controls_the_session_once_pg() {
        let mut rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
        let hosting = ForcedHosting::non_terminal("claude");
        let shared = Arc::get_mut(&mut rig.data.shared).unwrap();
        shared.router_ports.owner_wake = |_, channel| WOKEN.store(channel.get(), Ordering::SeqCst);
        rig.shared().settings.write().await.allowed_user_ids.push(2);

        let (kept, _) = rig.channel(45, Fault::Clean).await;
        let [_, proceed] = card(&rig, kept).await;
        assert!(click(&rig, kept, &proceed, 2).await.contains("소유자만"));
        assert_eq!(WOKEN.load(Ordering::SeqCst), 0);
        assert!(click(&rig, kept, &proceed, OWNER).await.contains("유지"));
        assert_eq!(WOKEN.swap(0, Ordering::SeqCst), kept.get());
        assert_eq!(rig.stored_selector(kept).await.as_deref(), Some("sid"));
        assert_eq!(queued(&rig, kept).await, 2);
        assert!(click(&rig, kept, &proceed, OWNER).await.contains("만료"));
        assert_eq!(WOKEN.load(Ordering::SeqCst), 0);
        assert!(refused(kept.get(), "after", Some(rig.api.http.clone())).is_none());

        let (cleared, _) = rig.channel(46, Fault::Clean).await;
        let [clear, _] = card(&rig, cleared).await;
        let reply = click(&rig, cleared, &clear, OWNER).await;
        assert!(reply.contains(SESSION_CLEARED_RESPONSE), "{reply}");
        assert_eq!(rig.stored_selector(cleared).await, None);
        assert_eq!(queued(&rig, cleared).await, 0);
        assert!(click(&rig, cleared, &clear, OWNER).await.contains("만료"));

        let (failed, _) = rig.channel(47, Fault::Publish(2)).await;
        let [clear, _] = card(&rig, failed).await;
        let reply = click(&rig, failed, &clear, OWNER).await;
        assert!(reply.contains("직접 `/clear`"), "{reply}");
        drop(hosting);
        rig.finish().await;
    }

    #[tokio::test]
    async fn two_terminal_refusals_post_one_card_without_native_registration() {
        use crate::services::discord::outbound::o_writer_io::GatewayPort;
        use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};
        use crate::services::tui_o::writer::{
            deliver::{ChannelWriter, Step},
            pieces::UnitDeriver,
            test_support::Harness,
        };
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
        use serde_json::json;

        let channel = 1_479_671_304_258_000_000_u64 + 51_000;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let next = AtomicU64::new(900_001);
        let api = Recorder::start_with(Arc::new(move |method, _| {
            if method != "POST" {
                return None;
            }
            let id = next.fetch_add(1, Ordering::Relaxed);
            let mut message = discord_mock::history_message_json(id, "", true);
            message["channel_id"] = json!(channel.to_string());
            tx.send(()).unwrap();
            Some(message)
        }))
        .await;
        let harness = Harness::build_channel(channel, |_| Vec::new());
        harness.gate.acquired();
        let port = Arc::new(GatewayPort::new(api.http.clone(), discord_mock::BOT_ID));
        let mut writer = ChannelWriter::new(
            harness.channel(),
            harness.gate.clone(),
            port,
            harness.lease.clone(),
            harness.alarms.clone(),
        );
        let mut deriver = UnitDeriver::new(channel, ShadowProvider::Claude);
        let mut start = 0;
        for id in ["terminal-one", "terminal-two"] {
            for row in [
                json!({"type":"user","uuid":id,"message":{"content":"request"}}),
                json!({"type":"system","subtype":"model_refusal_no_fallback","refusedUserMessageUuid":id}),
                json!({"type":"assistant","isApiErrorMessage":true,"message":{"stop_reason":"refusal"}}),
            ] {
                let line = row.to_string().into_bytes();
                let end = start + line.len() as u64 + 1;
                for item in deriver.derive(&CapturedRecord { start, end, line }) {
                    assert_eq!(writer.deliver(&item).await, Step::Done);
                }
                start = end;
            }
        }
        for _ in 0..3 {
            await_within(rx.recv(), WAIT_CAP).await.unwrap();
        }
        let posts: Vec<_> = api
            .take()
            .iter()
            .filter(|call| call.starts_with("POST "))
            .map(|call| body(call))
            .collect();
        assert_eq!(posts.len(), 3);
        assert!(posts[..2].iter().all(|message| {
            message["content"]
                .as_str()
                .is_some_and(|s| s.contains("안전 검토"))
        }));
        assert_eq!(posts[2]["components"][0]["type"], 17);
    }
}

#[tokio::test]
async fn slash_and_text_clear_refuse_foreign_owner_before_discard_pg() {
    let rig = Rig::start().await;
    for (n, entry) in [(101, Entry::Slash), (102, Entry::Text)] {
        let (channel, _) = rig.channel(n, Fault::Clean).await;
        sqlx::query("INSERT INTO intake_session_owners (provider, raw_channel_id, owner_instance_id, generation) VALUES ($1, $2, 'clear-remote-owner', 0)")
            .bind(rig.data.provider.as_str()).bind(channel.to_string()).execute(&rig.pool).await.unwrap();
        let mailbox = rig.shared().mailbox(channel);
        let before = mailbox.snapshot().await;
        let replies = rig.clear(entry, channel).await;
        assert_eq!(replies.len(), 1);
        assert!(replies[0].contains("clear-remote-owner"), "{replies:?}");
        assert!(
            !replies[0].contains(SESSION_CLEARED_RESPONSE),
            "{replies:?}"
        );
        let after = mailbox.snapshot().await;
        assert_eq!(
            after.v2_queue.map_or(0, |(depth, _)| depth),
            before.v2_queue.map_or(0, |(depth, _)| depth)
        );
        assert_eq!(after.v2_queue, before.v2_queue);
        assert_eq!(rig.stored_selector(channel).await.as_deref(), Some("sid"));
        assert!(rig.shared().catch_up_retry_pending.contains_key(&channel));
        let core = rig.shared().core.lock().await;
        assert_eq!(core.sessions[&channel].session_id.as_deref(), Some("sid"));
        assert!(!core.sessions[&channel].cleared);
    }
    rig.finish().await;
}

async fn invoke_text_stop(rig: &Rig, channel: ChannelId) {
    let mut message = serenity::Message::default();
    message.id = MessageId::new(channel.get() + 3);
    message.channel_id = channel;
    message.author.id = UserId::new(OWNER);
    message.author.name = "stop-entry".into();
    message.content = "!stop".into();
    assert!(
        crate::services::discord::commands::handle_text_command(
            &rig.ctx, &message, &rig.data, channel, "!stop"
        )
        .await
        .unwrap()
    );
}

#[tokio::test]
async fn text_stop_cancels_local_turn_when_pg_is_unavailable_pg() {
    let rig = Rig::start().await;
    let channel = ChannelId::new(104_581);
    let token = Arc::new(CancelToken::new());
    assert!(
        rig.shared()
            .mailbox(channel)
            .try_start_turn(
                token.clone(),
                UserId::new(OWNER),
                MessageId::new(channel.get() + 1),
            )
            .await
    );
    rig.pool.close().await;
    invoke_text_stop(&rig, channel).await;
    assert!(token.cancelled.load(Ordering::SeqCst));
    rig.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn text_stop_remote_owner_answers_once_through_forwarding_pg() {
    let rig = Rig::start().await;
    let channel = ChannelId::new(104_591);
    let holder = "remote-text-stop-holder";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://{address}");
    let _seam =
        crate::services::session_forwarding::loopback_seam::allow_loopback_for_test(address);
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let mut config = crate::config::Config::default();
    config.cluster.nodes.insert(
        holder.into(),
        crate::config::ClusterNodeConfig {
            trusted_forward_origin: Some(origin.clone()),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
        },
    );
    crate::config_live_reload::install(config);
    sqlx::query("INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at) VALUES ($1, 'online', $2, NOW())")
        .bind(holder).bind(serde_json::json!({"agentdesk_api":{"base_url": origin,"cancel_forwarding_v1":true}}))
        .execute(&rig.pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (session_key, provider, status, channel_id, instance_id, last_heartbeat) VALUES ('remote-stop-success-fixture', $1, 'turn_active', $2, $3, NOW())")
        .bind(rig.data.provider.as_str()).bind(channel.to_string()).bind(holder).execute(&rig.pool).await.unwrap();

    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    assert_ne!(local, holder);
    let received = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = received.clone();
    let peer = axum::Router::new().route(
        "/api/turns/{target}/cancel",
        axum::routing::post(
            move |axum::extract::Path(target): axum::extract::Path<String>,
                  headers: axum::http::HeaderMap,
                  axum::Json(body): axum::Json<Value>| {
                let seen = seen.clone();
                let local = local.clone();
                async move {
                    assert_eq!(target, channel.to_string());
                    assert_eq!(
                        headers["x-agentdesk-session-owner"].to_str().unwrap(),
                        holder
                    );
                    assert_eq!(headers["x-agentdesk-forwarded-by"].to_str().unwrap(), local);
                    assert_eq!(body, serde_json::json!({"force": false}));
                    seen.fetch_add(1, Ordering::SeqCst);
                    axum::Json(
                        serde_json::json!({"ok": true, "outcome": "herdr", "delivery": "sent"}),
                    )
                }
            },
        ),
    );
    let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    invoke_text_stop(&rig, channel).await;
    let calls = rig.api.take();
    let replies: Vec<_> = calls
        .iter()
        .filter(|call| call.starts_with("POST ") && call.contains("/messages "))
        .collect();
    assert_eq!(replies.len(), 1, "{calls:?}");
    assert!(
        replies[0].contains("holder 노드가 중지 키를 보냈어요"),
        "{calls:?}"
    );
    assert_eq!(received.load(Ordering::SeqCst), 1);
    server.abort();
    drop(_live);
    rig.finish().await;
}

async fn hold_execution_on_foreign_node(
    rig: &Rig,
    channel: ChannelId,
    state: crate::db::dispatched_sessions::hosted_execution::HostedState,
) {
    use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record};
    let key = rig.key(channel).await;
    let mut owner = owner(&channel.to_string());
    owner.discord_token_hash = rig.shared().token_hash.clone();
    owner.logical_key = key.rsplit_once(':').unwrap().1.into();
    owner.owner_node = "held-foreign-owner".into();
    let mut execution = record(&owner, "held-foreign-execution", state);
    execution.location.as_mut().unwrap().execution_node = owner.owner_node.clone();
    sqlx::query("UPDATE sessions SET identity_kind='discord_channel', discord_token_hash=$2, channel_id=$3, hosted_execution=$4 WHERE session_key=$1")
        .bind(&key).bind(&owner.discord_token_hash).bind(channel.to_string())
        .bind(serde_json::to_value(execution).unwrap()).execute(&rig.pool).await.unwrap();
    sqlx::query("INSERT INTO worker_nodes (instance_id, status, last_heartbeat_at) VALUES ($1, 'online', NOW())")
        .bind(&owner.owner_node).execute(&rig.pool).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn clear_ignores_retired_execution_of_an_online_former_node_pg() {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
    let (channel, _) = rig.channel(105, Fault::Clean).await;
    hold_execution_on_foreign_node(&rig, channel, HostedState::Retired).await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let _hosts = crate::config::session_hosts::force_for_test(
        Some(&local),
        &[(channel.get(), local.as_str())],
    );
    let _relation = force_relation_for_test(channel.get(), Relation::NotChild);
    let replies = rig.clear(Entry::Text, channel).await;
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(replies[0].contains("대화는 초기화했어요."), "{replies:?}");
    let queue = rig.shared().mailbox(channel).snapshot().await;
    assert!(queue.v2_queue.is_some_and(|(depth, _)| depth == 0));
    assert_eq!(rig.stored_selector(channel).await, None);
    rig.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn host_policy_clear_refuses_foreign_canonical_execution_pg() {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
    let (channel, _) = rig.channel(103, Fault::Clean).await;
    hold_execution_on_foreign_node(&rig, channel, HostedState::Bound).await;
    let mailbox = rig.shared().mailbox(channel);
    let before = mailbox.snapshot().await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    for (relation, direct_hosted) in [
        (Relation::Unresolved, false),
        (Relation::NotChild, false),
        (Relation::NotChild, true),
    ] {
        let configured = direct_hosted
            .then_some((channel.get(), local.as_str()))
            .into_iter()
            .collect::<Vec<_>>();
        let _hosts = crate::config::session_hosts::force_for_test(Some(&local), &configured);
        let _relation = force_relation_for_test(channel.get(), relation);
        let replies = rig.clear(Entry::Text, channel).await;
        assert_eq!(replies.len(), 1);
        assert!(
            replies[0].contains("held-foreign-owner"),
            "{relation:?}/{direct_hosted}: {replies:?}"
        );
        assert_eq!(
            mailbox
                .snapshot()
                .await
                .v2_queue
                .map_or(0, |(depth, _)| depth),
            before.v2_queue.map_or(0, |(depth, _)| depth)
        );
        assert_eq!(rig.stored_selector(channel).await.as_deref(), Some("sid"));
    }
    rig.finish().await;
}
