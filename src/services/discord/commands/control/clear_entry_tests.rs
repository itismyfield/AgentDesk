#![cfg(unix)]

use crate::services::session_host;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use poise::serenity_prelude as serenity;
use serde_json::Value;
use serenity::{ChannelId, MessageId, UserId};

use super::super::SESSION_CLEARED_RESPONSE;
use super::clear_persist_failure_tests::{Trap, trap_boundary_writes};
use crate::services::discord::admin_host_guard::tests::Recorder;
use crate::services::discord::host_defer_gate::tests::{map_channel, postgres};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{Data, SharedData};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::test_support::fail_queue_saves;
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, Intervention, InterventionMode, QueuePersistenceContext,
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

/// One failure a clear meets, the warning it must answer with, and whether a restart may still
/// restore the dequeued input.
#[derive(Clone, Copy, Debug)]
enum Fault {
    Clean,
    CorruptMarker,
    MarkerRemoval { times: usize, after: bool },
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
            Self::MarkerRemoval { times: 1, .. } | Self::Publish(1) => Some(LANDED),
            Self::Boundary(Trap::First) => Some(LANDED),
            Self::MarkerRemoval { .. } | Self::Publish(_) | Self::Boundary(_) => Some(FAILED),
            Self::UnreadableSnapshot => Some(FAILED),
            Self::ActiveMarker("unknown") => Some(STOP),
            Self::ActiveMarker(_) => None,
            Self::Clean | Self::CorruptMarker | Self::CorruptSnapshot | Self::ExternalMeta => None,
        }
    }
}

const FAULTS: [Fault; 15] = [
    Fault::Clean,
    Fault::CorruptMarker,
    Fault::MarkerRemoval {
        times: 1,
        after: false,
    },
    Fault::MarkerRemoval {
        times: 1,
        after: true,
    },
    Fault::MarkerRemoval {
        times: 2,
        after: false,
    },
    Fault::CorruptSnapshot,
    Fault::UnreadableSnapshot,
    Fault::ExternalMeta,
    Fault::Publish(1),
    Fault::Publish(2),
    Fault::Boundary(Trap::First),
    Fault::Boundary(Trap::Every),
    Fault::ActiveMarker("unknown"),
    Fault::ActiveMarker("tmux"),
    Fault::ActiveMarker("herdr"),
];

/// An Antigravity runtime on PostgreSQL whose Discord REST calls land in a recorder.
struct Rig {
    api: Recorder,
    ctx: serenity::Context,
    data: Data,
    pool: sqlx::PgPool,
    db: crate::db::test_postgres_db::TestPostgresDb,
    gateway: tokio::task::JoinHandle<()>,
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

    /// The provider session PostgreSQL would hand the next launch to resume.
    async fn stored_selector(&self, channel: ChannelId) -> Option<String> {
        let query = "SELECT claude_session_id FROM sessions WHERE session_key = $1";
        let query = sqlx::query_scalar::<_, Option<String>>(query).bind(self.key(channel).await);
        query.fetch_one(&self.pool).await.expect("stored selector")
    }

    /// A channel with a provider session, one input dequeued behind its marker, one queued
    /// behind it and an armed catch-up retry; `fault` is then set up.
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
        let mailbox = self.shared().mailbox(channel);
        for (offset, author) in [(1, 7), (2, 8)] {
            let input = input(MessageId::new(channel.get() + offset), author);
            assert!(mailbox.enqueue(input, self.persistence()).await.enqueued);
        }
        let mut token = None;
        if let Fault::ActiveMarker(kind) = fault {
            let active = Arc::new(CancelToken::new());
            let name = format!("adk-clear-entry-{kind}-{n}");
            let marker = session_host::session_temp_path(&name, "host_kind");
            std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(marker, kind).unwrap();
            active.bind_unmanaged_session_name(&name);
            let owner = UserId::new(OWNER);
            let start = crate::services::discord::mailbox_try_start_turn;
            let id = MessageId::new(channel.get() + 4);
            assert!(start(self.shared(), channel, active.clone(), owner, id).await);
            crate::services::discord::increment_global_active(self.shared(), "other channel");
            crate::services::discord::increment_global_active(self.shared(), "cleared turn");
            token = Some(active);
        } else {
            let taken = mailbox.take_next_soft(self.persistence()).await;
            assert!(taken.intervention.is_some(), "the first input is dequeued");
        }
        let arm = crate::services::discord::catch_up::retry_state::arm_catch_up_retry_for_tests;
        arm(self.shared(), channel, channel.get());
        let (queue, marker) = (self.file(channel, "json"), self.file(channel, "dispatch"));
        let registry = ChannelMailboxRegistry::fail_clear_removals;
        match fault {
            Fault::CorruptMarker => std::fs::write(&marker, "{").unwrap(),
            Fault::MarkerRemoval { times, after } => registry(channel, true, times, after),
            Fault::CorruptSnapshot => std::fs::write(&queue, "{not json").unwrap(),
            Fault::UnreadableSnapshot => {
                std::fs::remove_file(&queue).unwrap();
                std::fs::create_dir(&queue).unwrap();
            }
            Fault::ExternalMeta => {
                let record = r#"{"version":1,"items":[],"terminal_identities":[{"primary":5,
                    "queued_generation":1,"sources":[{"message_id":5,"queued_generation":1}]}]}"#;
                std::fs::write(&queue, record).unwrap();
            }
            Fault::Publish(times) => fail_queue_saves(channel, times),
            Fault::Boundary(trap) => trap_boundary_writes(&self.pool, trap).await,
            Fault::Clean | Fault::ActiveMarker(_) => {}
        }
        (channel, token)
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

async fn run_matrix(entry: Entry) {
    let rig = Rig::start().await;
    for (n, fault) in FAULTS.into_iter().enumerate() {
        let case = format!("{entry:?}/{fault:?}");
        let (channel, token) = rig.channel(n as u64, fault).await;

        let replies = rig.clear(entry, channel).await;

        // The queued input waits; the dequeued one is starting and an active turn's is running.
        let notice = match fault {
            Fault::CorruptMarker
            | Fault::UnreadableSnapshot
            | Fault::MarkerRemoval { times: 2, .. }
            | Fault::Publish(2) => {
                "대기 메시지 수를 확인하지 못했어요.\n세션 정리를 아직 확인하지 못했어요."
                    .to_string()
            }
            Fault::ActiveMarker(_) => {
                format!("{SESSION_CLEARED_RESPONSE}\n대기 메시지 2건을 비웠어요.")
            }
            _ => format!("{SESSION_CLEARED_RESPONSE}\n대기 메시지 1건을 비웠어요."),
        };
        let expected = match fault.warning() {
            Some(warning) => format!("{notice}\n{warning}"),
            None => notice,
        };
        assert_eq!(replies, [expected], "{case}: one notice, one warning line");
        let shared = rig.shared();
        let live = shared.mailbox(channel).snapshot().await;
        assert!(live.intervention_queue.is_empty(), "{case}: queue");
        assert_eq!(live.pending_user_dispatch, None, "{case}: reservation");
        assert!(live.cancel_token.is_none(), "{case}: active anchor");
        assert!(
            !shared.catch_up_retry_pending.contains_key(&channel),
            "{case}: retry"
        );
        let checkpoint = shared.last_message_ids.get(&channel).map(|id| *id);
        assert!(
            checkpoint >= Some(channel.get() + 2),
            "{case}: {checkpoint:?}"
        );
        let core = shared.core.lock().await;
        let session = &core.sessions[&channel];
        assert_eq!(
            (session.session_id.as_deref(), session.cleared),
            (None, true),
            "{case}"
        );
        drop(core);
        assert_eq!(
            rig.stored_selector(channel).await,
            None,
            "{case}: nothing to resume"
        );
        if let Some(token) = token {
            assert!(
                token.cancelled.load(Ordering::SeqCst),
                "{case}: the turn is stopped"
            );
            assert_eq!(
                shared.restart.global_active.load(Ordering::SeqCst),
                1,
                "{case}"
            );
            shared.restart.global_active.store(0, Ordering::SeqCst);
        }
        let removed = shared.mailboxes.remove_idle_entry(channel).await;
        assert_eq!(removed, MailboxPurgeOutcome::Removed, "{case}");
        let successor = shared.mailbox(channel);
        let hydrated = successor
            .hydrate_pending_queue_from_disk(rig.persistence())
            .await;
        assert_eq!(
            hydrated.absorbed, 0,
            "{case}: the successor restores nothing"
        );
        let taken = successor.take_next_soft(rig.persistence()).await;
        assert!(taken.intervention.is_none(), "{case}: nor takes anything");
        if let Fault::ExternalMeta = fault {
            let kept: Value =
                serde_json::from_slice(&std::fs::read(rig.file(channel, "json")).unwrap()).unwrap();
            assert_eq!(
                kept["terminal_identities"][0]["primary"], 5,
                "{case}: submitted sources kept"
            );
        }
        // A queue path that is a directory refuses every write, a new input's too.
        if !matches!(fault, Fault::UnreadableSnapshot) {
            let fresh = input(MessageId::new(channel.get() + 5), 7);
            assert!(
                successor.enqueue(fresh, rig.persistence()).await.enqueued,
                "{case}: new input"
            );
            // A restart reads the files alone; only the discarded inputs count as revived.
            let restart = ChannelMailboxRegistry::default().handle(channel);
            restart
                .hydrate_pending_queue_from_disk(rig.persistence())
                .await;
            let restored = restart.snapshot().await.intervention_queue;
            let discarded = [channel.get() + 1, channel.get() + 2].map(MessageId::new);
            let revived = restored.iter().flat_map(|item| &item.source_message_ids);
            let revived = revived.into_iter().any(|id| discarded.contains(id));
            let allowed = fault.warning() == Some(FAILED);
            assert!(
                !revived || allowed,
                "{case}: only a twice-failed write lets a restart restore"
            );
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

            // A pre-migration table still yields its row count without a detail column.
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
        rig.shared()
            .mailbox(channel)
            .enqueue(fresh, rig.persistence())
            .await
            .enqueued
    );

    rig.pool.close().await;
    let restarted =
        crate::db::postgres::connect_test_pool(&rig.db.database_url, "clear audit recovery")
            .await
            .unwrap();
    crate::db::discord_audit::publish_pending(&restarted, None)
        .await
        .unwrap();
    crate::db::discord_audit::publish_pending(&restarted, None)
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
        .hydrate_pending_queue_from_disk(rig.persistence())
        .await;
    assert_eq!(mailbox.snapshot().await.intervention_queue.len(), 1);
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

#[tokio::test]
async fn slash_clear_spools_a_stalled_audit_insert_and_discards_queue_pg() {
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use std::time::Duration;

    await_within(async {
        let rig = Rig::start().await;
        let (channel, _) = rig.channel(34, Fault::Clean).await;
        sqlx::raw_sql(
            "CREATE FUNCTION delay_clear_audit() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.action = 'reset' THEN PERFORM pg_sleep(15); END IF;
                 RETURN NEW;
             END $$;
             CREATE TRIGGER delay_clear_audit BEFORE INSERT ON audit_logs
                 FOR EACH ROW EXECUTE FUNCTION delay_clear_audit();",
        )
        .execute(&rig.pool)
        .await
        .unwrap();

        let replies = await_within(rig.clear(Entry::Slash, channel), Duration::from_secs(8)).await;
        assert_eq!(replies.len(), 1);
        assert!(replies[0].starts_with(SESSION_CLEARED_RESPONSE));
        let mailbox = rig.shared().mailbox(channel);
        assert!(mailbox.snapshot().await.intervention_queue.is_empty());
        let restarted = ChannelMailboxRegistry::default().handle(channel);
        restarted.hydrate_pending_queue_from_disk(rig.persistence()).await;
        assert!(restarted.snapshot().await.intervention_queue.is_empty());

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_logs WHERE action = 'reset'")
            .fetch_one(&rig.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        sqlx::query("DROP TRIGGER delay_clear_audit ON audit_logs")
            .execute(&rig.pool)
            .await
            .unwrap();
        crate::db::discord_audit::publish_pending(&rig.pool, None).await.unwrap();
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT detail->>'channel_id', detail->>'outcome' FROM audit_logs WHERE action = 'reset'",
        )
        .fetch_all(&rig.pool)
        .await
        .unwrap();
        assert_eq!(rows, [(channel.get().to_string(), "cleared".into())]);
        rig.finish().await;
    }, WAIT_CAP).await;
}

#[tokio::test]
async fn clear_survives_audit_outage_and_transient_lookup_pg() {
    use std::sync::atomic::AtomicUsize;

    let transient_channel = ChannelId::new(1_479_671_304_508_000_000);
    let transient_name = format!("adk-clear-transient-{}", uuid::Uuid::new_v4().simple());
    let lookups = Arc::new(AtomicUsize::new(0));
    let seen_lookups = lookups.clone();
    let expected_path = format!("/api/v10/channels/{}", transient_channel.get());
    let name_for_api = transient_name.clone();
    let api = Recorder::start_with_status(Arc::new(move |method, uri| {
        if *method == axum::http::Method::GET && uri.path() == expected_path {
            let attempt = seen_lookups.fetch_add(1, Ordering::SeqCst);
            if attempt < 2 {
                return Some((
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::json!({"message": "transient lookup failure"}),
                ));
            }
            return Some((
                axum::http::StatusCode::OK,
                serde_json::json!({
                    "id": transient_channel.get().to_string(),
                    "type": 0,
                    "name": name_for_api,
                    "guild_id": "1",
                    "position": 0,
                    "permission_overwrites": [],
                    "nsfw": false,
                    "parent_id": null,
                }),
            ));
        }
        None
    }))
    .await;

    let rig = Rig::start_with_api(api, PROVIDER).await;
    let outage_channel = ChannelId::new(1_479_671_304_341_000_000);
    let outage_name = format!("adk-clear-outage-{}", uuid::Uuid::new_v4().simple());
    map_channel(rig.shared(), outage_channel, &outage_name).await;
    let outage_key = rig.key(outage_channel).await;
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, claude_session_id)
         VALUES ($1, $2, 'idle', 'sid')",
    )
    .bind(&outage_key)
    .bind(PROVIDER.as_str())
    .execute(&rig.pool)
    .await
    .unwrap();
    for (offset, author) in [(1, 7), (2, 8)] {
        assert!(
            rig.shared()
                .mailbox(outage_channel)
                .enqueue(
                    input(MessageId::new(outage_channel.get() + offset), author),
                    rig.persistence(),
                )
                .await
                .enqueued
        );
    }
    let active = Arc::new(CancelToken::new());
    assert!(
        crate::services::discord::mailbox_try_start_turn(
            rig.shared(),
            outage_channel,
            active.clone(),
            UserId::new(OWNER),
            MessageId::new(outage_channel.get() + 4),
        )
        .await
    );
    crate::services::discord::increment_global_active(rig.shared(), "outage clear turn");

    sqlx::query(
        "ALTER TABLE audit_logs ADD CONSTRAINT reject_reset_stage CHECK (action <> 'reset') NOT VALID",
    )
    .execute(&rig.pool)
    .await
    .unwrap();
    let replies = rig.clear(Entry::Slash, outage_channel).await;
    assert_eq!(replies.len(), 1);
    assert!(replies[0].starts_with(SESSION_CLEARED_RESPONSE));
    let snapshot = rig.shared().mailbox(outage_channel).snapshot().await;
    assert!(snapshot.intervention_queue.is_empty());
    assert!(snapshot.cancel_token.is_none());
    assert_eq!(rig.stored_selector(outage_channel).await, None);

    // Simulate a truncated crash line without a trailing newline, then spill a second clear.
    let spool_dir = crate::config::runtime_root()
        .unwrap()
        .join("runtime")
        .join("discord_audit_spool");
    let spool_file = std::fs::read_dir(&spool_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
        .expect("outage clear created a durable audit spool");
    let primary_spool = spool_dir.join(format!(
        "{}.jsonl",
        &spool_file.file_name().unwrap().to_str().unwrap()[..16]
    ));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&spool_file)
            .unwrap();
        write!(f, "{{\"spool_id\":\"truncated-crash\",\"key\":\"broken").unwrap();
        f.sync_all().unwrap();
    }
    let second_outage = ChannelId::new(1_479_671_304_425_000_000);
    let second_name = format!("adk-clear-outage2-{}", uuid::Uuid::new_v4().simple());
    map_channel(rig.shared(), second_outage, &second_name).await;
    let second_key = rig.key(second_outage).await;
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, claude_session_id)
         VALUES ($1, $2, 'idle', 'sid')",
    )
    .bind(&second_key)
    .bind(PROVIDER.as_str())
    .execute(&rig.pool)
    .await
    .unwrap();
    let replies = rig.clear(Entry::Slash, second_outage).await;
    assert_eq!(replies.len(), 1);
    assert!(replies[0].starts_with(SESSION_CLEARED_RESPONSE));

    sqlx::query("ALTER TABLE audit_logs DROP CONSTRAINT reject_reset_stage")
        .execute(&rig.pool)
        .await
        .unwrap();

    let transient_key = super::build_fallback_session_key_for_clear(
        &rig.shared().token_hash,
        &PROVIDER,
        &transient_name,
    );
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, claude_session_id)
         VALUES ($1, $2, 'idle', 'sid')",
    )
    .bind(&transient_key)
    .bind(PROVIDER.as_str())
    .execute(&rig.pool)
    .await
    .unwrap();
    assert!(
        rig.shared()
            .mailbox(transient_channel)
            .enqueue(
                input(MessageId::new(transient_channel.get() + 1), 9),
                rig.persistence()
            )
            .await
            .enqueued
    );
    // Late session-key resolution retries transient 500s and upgrades partial audit to session target.
    trap_boundary_writes(&rig.pool, Trap::Every).await;
    let replies = rig.clear(Entry::Slash, transient_channel).await;
    trap_boundary_writes(&rig.pool, Trap::Off).await;
    assert_eq!(replies.len(), 1);
    assert!(replies[0].starts_with(SESSION_CLEARED_RESPONSE));
    assert!(replies[0].contains(FAILED));
    assert!(lookups.load(Ordering::SeqCst) >= 3);
    let transient_selector: Option<String> =
        sqlx::query_scalar("SELECT claude_session_id FROM sessions WHERE session_key = $1")
            .bind(&transient_key)
            .fetch_one(&rig.pool)
            .await
            .unwrap();
    assert_eq!(transient_selector, None);

    // Queue discard must complete on disk even while the sessions table holds ACCESS EXCLUSIVE.
    let locker =
        crate::db::postgres::connect_test_pool(&rig.db.database_url, "audit lock contention")
            .await
            .unwrap();
    let locked_sessions_channel = ChannelId::new(1_479_671_304_591_000_000);
    let locked_sessions_name = format!("adk-clear-locked-{}", uuid::Uuid::new_v4().simple());
    map_channel(rig.shared(), locked_sessions_channel, &locked_sessions_name).await;
    let locked_sessions_key = rig.key(locked_sessions_channel).await;
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, claude_session_id)
         VALUES ($1, $2, 'idle', 'sid')",
    )
    .bind(&locked_sessions_key)
    .bind(PROVIDER.as_str())
    .execute(&rig.pool)
    .await
    .unwrap();
    assert!(
        rig.shared()
            .mailbox(locked_sessions_channel)
            .enqueue(
                input(MessageId::new(locked_sessions_channel.get() + 1), 10),
                rig.persistence(),
            )
            .await
            .enqueued
    );
    let mut sessions_lock_tx = locker.begin().await.unwrap();
    sqlx::query("LOCK TABLE sessions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *sessions_lock_tx)
        .await
        .unwrap();
    let locked_clear = rig.clear(Entry::Slash, locked_sessions_channel);
    let verify_discard_while_locked = async {
        crate::test_support::wait::await_within(
            async {
                loop {
                    let live_empty = rig
                        .shared()
                        .mailbox(locked_sessions_channel)
                        .snapshot()
                        .await
                        .intervention_queue
                        .is_empty();
                    if live_empty {
                        let restart =
                            ChannelMailboxRegistry::default().handle(locked_sessions_channel);
                        restart
                            .hydrate_pending_queue_from_disk(rig.persistence())
                            .await;
                        if restart.snapshot().await.intervention_queue.is_empty() {
                            break;
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            },
            std::time::Duration::from_secs(5),
        )
        .await;
        sessions_lock_tx.rollback().await.unwrap();
    };
    let (locked_replies, ()) = tokio::join!(locked_clear, verify_discard_while_locked);
    assert_eq!(locked_replies.len(), 1);
    assert!(locked_replies[0].starts_with(SESSION_CLEARED_RESPONSE));

    // Crash while waiting on selector row lock after session lookup still recovers session/partial.
    let row_locked_channel = ChannelId::new(1_479_671_304_675_000_000);
    let row_locked_name = format!("adk-clear-rowlock-{}", uuid::Uuid::new_v4().simple());
    map_channel(rig.shared(), row_locked_channel, &row_locked_name).await;
    let row_locked_key = rig.key(row_locked_channel).await;
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, claude_session_id)
         VALUES ($1, $2, 'idle', 'sid')",
    )
    .bind(&row_locked_key)
    .bind(PROVIDER.as_str())
    .execute(&rig.pool)
    .await
    .unwrap();
    assert!(
        rig.shared()
            .mailbox(row_locked_channel)
            .enqueue(
                input(MessageId::new(row_locked_channel.get() + 1), 11),
                rig.persistence(),
            )
            .await
            .enqueued
    );
    let mut row_lock_tx = locker.begin().await.unwrap();
    sqlx::query("SELECT id FROM sessions WHERE session_key = $1 FOR UPDATE")
        .bind(&row_locked_key)
        .fetch_one(&mut *row_lock_tx)
        .await
        .unwrap();
    {
        let interrupted_clear = rig.clear(Entry::Slash, row_locked_channel);
        let wait_session_partial = crate::test_support::wait::await_within(
            async {
                loop {
                    let staged: Option<i64> = sqlx::query_scalar(
                        "SELECT 1::bigint FROM audit_logs
                         WHERE entity_type = 'session' AND entity_id = $1
                           AND detail->>'outcome' = 'partial'",
                    )
                    .bind(&row_locked_key)
                    .fetch_optional(&rig.pool)
                    .await
                    .unwrap();
                    if staged.is_some() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            },
            std::time::Duration::from_secs(5),
        );
        tokio::select! {
            _ = interrupted_clear => panic!("clear should still be blocked on selector row lock"),
            () = wait_session_partial => {}
        }
    }
    row_lock_tx.rollback().await.unwrap();

    let lock_contended_channel = ChannelId::new(1_479_671_304_758_000_000);
    let lock_contended_name = format!("adk-clear-spoollock-{}", uuid::Uuid::new_v4().simple());
    map_channel(rig.shared(), lock_contended_channel, &lock_contended_name).await;
    let lock_contended_key = rig.key(lock_contended_channel).await;
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, claude_session_id)
         VALUES ($1, $2, 'idle', 'sid')",
    )
    .bind(&lock_contended_key)
    .bind(PROVIDER.as_str())
    .execute(&rig.pool)
    .await
    .unwrap();
    for (offset, author) in [(1, 12), (2, 13)] {
        assert!(
            rig.shared()
                .mailbox(lock_contended_channel)
                .enqueue(
                    input(
                        MessageId::new(lock_contended_channel.get() + offset),
                        author
                    ),
                    rig.persistence(),
                )
                .await
                .enqueued
        );
    }
    let mut contended_tx = locker.begin().await.unwrap();
    sqlx::query("LOCK TABLE audit_logs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *contended_tx)
        .await
        .unwrap();
    let contended_replies = crate::test_support::wait::await_within(
        rig.clear(Entry::Slash, lock_contended_channel),
        std::time::Duration::from_secs(10),
    )
    .await;
    assert_eq!(contended_replies.len(), 1);
    assert!(contended_replies[0].starts_with(SESSION_CLEARED_RESPONSE));
    assert!(
        rig.shared()
            .mailbox(lock_contended_channel)
            .snapshot()
            .await
            .intervention_queue
            .is_empty()
    );
    let contended_restart = ChannelMailboxRegistry::default().handle(lock_contended_channel);
    contended_restart
        .hydrate_pending_queue_from_disk(rig.persistence())
        .await;
    assert!(
        contended_restart
            .snapshot()
            .await
            .intervention_queue
            .is_empty()
    );
    contended_tx.rollback().await.unwrap();

    // Spool replay must honor the 1s lock timeout instead of blocking maintenance indefinitely.
    let mut lock_tx = locker.begin().await.unwrap();
    sqlx::query("LOCK TABLE audit_logs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock_tx)
        .await
        .unwrap();
    rig.pool.close().await;
    let restarted =
        crate::db::postgres::connect_test_pool(&rig.db.database_url, "outage audit recovery")
            .await
            .unwrap();
    let blocked = crate::test_support::wait::await_within(
        crate::db::discord_audit::publish_pending(&restarted, None),
        std::time::Duration::from_secs(5),
    )
    .await;
    let err = blocked.expect_err("spool replay must time out under table lock");
    assert!(
        matches!(&err, sqlx::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut)
            || matches!(
                err.as_database_error()
                    .and_then(|error| error.code())
                    .as_deref(),
                Some("55P03" | "57014")
            ),
        "expected a client or PostgreSQL timeout, got: {err}"
    );
    lock_tx.rollback().await.unwrap();

    crate::db::discord_audit::publish_pending(&restarted, None)
        .await
        .unwrap();
    let mut rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT entity_type, entity_id, actor, detail->>'outcome'
         FROM audit_logs WHERE action = 'reset' ORDER BY entity_id COLLATE \"C\"",
    )
    .fetch_all(&restarted)
    .await
    .unwrap();

    let mut expected = vec![
        (
            "session".into(),
            outage_key,
            OWNER.to_string(),
            "cleared".into(),
        ),
        (
            "session".into(),
            second_key,
            OWNER.to_string(),
            "cleared".into(),
        ),
        (
            "session".into(),
            transient_key,
            OWNER.to_string(),
            "partial".into(),
        ),
        (
            "session".into(),
            locked_sessions_key,
            OWNER.to_string(),
            "cleared".into(),
        ),
        (
            "session".into(),
            row_locked_key,
            OWNER.to_string(),
            "partial".into(),
        ),
        (
            "session".into(),
            lock_contended_key,
            OWNER.to_string(),
            "cleared".into(),
        ),
    ];
    expected.sort_by(|a, b| a.1.cmp(&b.1));
    rows.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(rows, expected);

    // Stale channel/partial spool entries must not overwrite session/partial in pending or audit_logs.
    let owner = OWNER.to_string();
    let partial = serde_json::json!({"command": "/clear", "outcome": "partial"});
    let cleared = serde_json::json!({"command": "/clear", "outcome": "cleared"});
    crate::db::discord_audit::stage(
        &restarted,
        crate::db::discord_audit::Event {
            key: "reset:partial-published",
            entity_type: "session",
            entity_id: "sess-partial-published",
            action: "reset",
            actor: &owner,
            detail: partial.clone(),
        },
    )
    .await
    .unwrap();
    crate::db::discord_audit::publish_pending(&restarted, Some("reset:partial-published"))
        .await
        .unwrap();
    crate::db::discord_audit::stage(
        &restarted,
        crate::db::discord_audit::Event {
            key: "reset:partial-pending",
            entity_type: "session",
            entity_id: "sess-partial-pending",
            action: "reset",
            actor: &owner,
            detail: partial.clone(),
        },
    )
    .await
    .unwrap();
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&primary_spool)
            .unwrap();
        for (spool_id, key, channel_id) in [
            ("stale-published", "reset:partial-published", "999001"),
            ("stale-pending", "reset:partial-pending", "999002"),
        ] {
            let line = serde_json::json!({
                "spool_id": spool_id,
                "key": key,
                "entity_type": "channel",
                "entity_id": channel_id,
                "action": "reset",
                "actor": owner,
                "detail": partial,
                "recorded_at": chrono::Utc::now(),
            });
            writeln!(f, "\n{line}").unwrap();
        }
        f.sync_all().unwrap();
    }
    crate::db::discord_audit::publish_pending(&restarted, None)
        .await
        .unwrap();
    let kept: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT discord_event_key, entity_type, entity_id, detail->>'outcome'
         FROM audit_logs
         WHERE discord_event_key IN ('reset:partial-published', 'reset:partial-pending')
         ORDER BY discord_event_key",
    )
    .fetch_all(&restarted)
    .await
    .unwrap();
    assert_eq!(
        kept,
        [
            (
                "reset:partial-pending".into(),
                "session".into(),
                "sess-partial-pending".into(),
                "partial".into(),
            ),
            (
                "reset:partial-published".into(),
                "session".into(),
                "sess-partial-published".into(),
                "partial".into(),
            ),
        ],
    );
    // Promoting partial to cleared with a channel fallback still keeps the richer session target.
    crate::db::discord_audit::stage(
        &restarted,
        crate::db::discord_audit::Event {
            key: "reset:partial-published",
            entity_type: "channel",
            entity_id: "999001",
            action: "reset",
            actor: &owner,
            detail: cleared,
        },
    )
    .await
    .unwrap();
    crate::db::discord_audit::publish_pending(&restarted, Some("reset:partial-published"))
        .await
        .unwrap();
    let promoted: (String, String, String) = sqlx::query_as(
        "SELECT entity_type, entity_id, detail->>'outcome'
         FROM audit_logs WHERE discord_event_key = 'reset:partial-published'",
    )
    .fetch_one(&restarted)
    .await
    .unwrap();
    assert_eq!(
        promoted,
        (
            "session".into(),
            "sess-partial-published".into(),
            "cleared".into(),
        )
    );

    // Writable spool falls back within the 1s lock timeout; unwritable spool fails open instead of blocking.
    let mut lock_for_spool = locker.begin().await.unwrap();
    sqlx::query("LOCK TABLE audit_logs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock_for_spool)
        .await
        .unwrap();
    let release_spool = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(2_200)).await;
        lock_for_spool.rollback().await.unwrap();
    });
    let spooled_started = std::time::Instant::now();
    let spooled_outcome = crate::db::discord_audit::stage(
        &restarted,
        crate::db::discord_audit::Event {
            key: "reset:live-spool-on-lock",
            entity_type: "session",
            entity_id: "sess-live-spool",
            action: "reset",
            actor: &owner,
            detail: partial,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        spooled_outcome,
        crate::db::discord_audit::StageOutcome::Spooled
    );
    assert!(
        spooled_started.elapsed() < std::time::Duration::from_millis(1_900),
        "live stage with writable spool must spill within lock timeout, took {:?}",
        spooled_started.elapsed()
    );
    release_spool.await.unwrap();
    crate::db::discord_audit::publish_pending(&restarted, Some("reset:live-spool-on-lock"))
        .await
        .unwrap();

    let mut held_lock = locker.begin().await.unwrap();
    sqlx::query("LOCK TABLE audit_logs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held_lock)
        .await
        .unwrap();
    let inject_buffered = crate::test_support::wait::await_within(
        crate::db::discord_audit::stage(
            &restarted,
            crate::db::discord_audit::Event {
                key: "inject:fail-open-on-lock",
                entity_type: "channel",
                entity_id: "999003",
                action: "inject",
                actor: "api:server-admin",
                detail: serde_json::json!({"outcome": "discord_posted"}),
            },
        ),
        std::time::Duration::from_secs(3),
    )
    .await
    .unwrap();
    assert_eq!(
        inject_buffered,
        crate::db::discord_audit::StageOutcome::Spooled
    );
    let mut fail_open_audit = super::clear_audit::ClearAudit::new(
        &restarted,
        ChannelId::new(999_004),
        UserId::new(OWNER),
        "/clear",
    );
    let mut clear_report = super::ClearReport::default();
    clear_report.discarded = Some(std::collections::BTreeSet::new());
    crate::test_support::wait::await_within(
        async {
            fail_open_audit.checkpoint(None).await;
            fail_open_audit.record_session_key("sess-fail-open").await;
            fail_open_audit.finish(&clear_report).await;
        },
        std::time::Duration::from_secs(6),
    )
    .await;
    held_lock.rollback().await.unwrap();
    crate::db::discord_audit::publish_pending(&restarted, None)
        .await
        .unwrap();
    let recovered_after_unwritable_spool: Vec<(String, String, String, String, String)> =
        sqlx::query_as(
            "SELECT entity_type, entity_id, action, actor, detail->>'outcome'
             FROM audit_logs
             WHERE discord_event_key = 'inject:fail-open-on-lock' OR entity_id = 'sess-fail-open'
             ORDER BY action",
        )
        .fetch_all(&restarted)
        .await
        .unwrap();
    assert_eq!(
        recovered_after_unwritable_spool,
        [
            (
                "channel".into(),
                "999003".into(),
                "inject".into(),
                "api:server-admin".into(),
                "discord_posted".into(),
            ),
            (
                "session".into(),
                "sess-fail-open".into(),
                "reset".into(),
                OWNER.to_string(),
                "cleared".into(),
            ),
        ],
    );

    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&primary_spool)
            .unwrap();
        for (spool_id, key, sess) in [
            ("compact-1", "reset:compact-keep-1", "sess-compact-1"),
            ("compact-2", "reset:compact-keep-2", "sess-compact-2"),
        ] {
            let line = serde_json::json!({
                "spool_id": spool_id,
                "key": key,
                "entity_type": "session",
                "entity_id": sess,
                "action": "reset",
                "actor": owner,
                "detail": {"command": "/clear", "outcome": "cleared"},
                "recorded_at": chrono::Utc::now(),
            });
            writeln!(f, "\n{line}").unwrap();
        }
        f.sync_all().unwrap();
    }
    sqlx::raw_sql(
        "CREATE FUNCTION delay_and_reject_compact_keep2() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.discord_event_key = 'reset:compact-keep-2' THEN
                 PERFORM pg_sleep(0.4);
                 RAISE EXCEPTION 'reject compact keep2';
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER delay_and_reject_compact_keep2 BEFORE INSERT ON audit_logs
             FOR EACH ROW EXECUTE FUNCTION delay_and_reject_compact_keep2();",
    )
    .execute(&restarted)
    .await
    .unwrap();
    crate::db::discord_audit::publish_pending(&restarted, None)
        .await
        .unwrap();
    sqlx::raw_sql(
        "DROP TRIGGER delay_and_reject_compact_keep2 ON audit_logs;
         DROP FUNCTION delay_and_reject_compact_keep2();",
    )
    .execute(&restarted)
    .await
    .unwrap();
    crate::db::discord_audit::publish_pending(&restarted, None)
        .await
        .unwrap();
    let compact_recovered: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT discord_event_key, entity_id, detail->>'outcome'
         FROM audit_logs
         WHERE discord_event_key IN ('reset:compact-keep-1', 'reset:compact-keep-2')
         ORDER BY discord_event_key",
    )
    .fetch_all(&restarted)
    .await
    .unwrap();
    assert_eq!(
        compact_recovered,
        [
            (
                "reset:compact-keep-1".into(),
                "sess-compact-1".into(),
                "cleared".into(),
            ),
            (
                "reset:compact-keep-2".into(),
                "sess-compact-2".into(),
                "cleared".into(),
            ),
        ],
    );
    locker.close().await;
    restarted.close().await;
    rig.finish().await;
}

#[tokio::test]
async fn discord_audit_spool_handles_corrupt_utf8_pool_timeout_and_host_alias_pg() {
    use std::io::Write;
    use std::time::{Duration, Instant};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = OWNER.to_string();

    // Truncated non-UTF-8 bytes between valid records must not block recovery of either record.
    sqlx::query(
        "ALTER TABLE audit_logs ADD CONSTRAINT reject_reset_utf8 CHECK (action <> 'reset') NOT VALID",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        crate::db::discord_audit::stage(
            &pool,
            crate::db::discord_audit::Event {
                key: "reset:utf8-before",
                entity_type: "session",
                entity_id: "sess-utf8-before",
                action: "reset",
                actor: &owner,
                detail: serde_json::json!({"channel_id": "1001", "command": "/clear", "outcome": "cleared"}),
            },
        )
        .await
        .unwrap(),
        crate::db::discord_audit::StageOutcome::Spooled,
    );
    let spool_dir = crate::config::runtime_root()
        .unwrap()
        .join("runtime")
        .join("discord_audit_spool");
    let spool_file = std::fs::read_dir(&spool_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
        .expect("spool file created");
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&spool_file)
            .unwrap();
        f.write_all(b"{\"spool_id\":\"truncated-utf8\",\"key\":\"\xED")
            .unwrap();
        f.sync_all().unwrap();
    }
    assert_eq!(
        crate::db::discord_audit::stage(
            &pool,
            crate::db::discord_audit::Event {
                key: "reset:utf8-after",
                entity_type: "session",
                entity_id: "sess-utf8-after",
                action: "reset",
                actor: &owner,
                detail: serde_json::json!({"channel_id": "1002", "command": "/clear", "outcome": "cleared"}),
            },
        )
        .await
        .unwrap(),
        crate::db::discord_audit::StageOutcome::Spooled,
    );
    sqlx::query("ALTER TABLE audit_logs DROP CONSTRAINT reject_reset_utf8")
        .execute(&pool)
        .await
        .unwrap();

    // Recover the spooled records via a different host alias pointing to the same database.
    let alt_opts = {
        let opts: sqlx::postgres::PgConnectOptions = db.database_url.parse().unwrap();
        let alt_host = if opts.get_host() == "localhost" {
            "127.0.0.1"
        } else {
            "localhost"
        };
        opts.host(alt_host)
    };
    let alt_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(alt_opts)
        .await
        .unwrap();
    crate::db::discord_audit::publish_pending(&alt_pool, None)
        .await
        .unwrap();
    let recovered: Vec<String> = sqlx::query_scalar(
        "SELECT discord_event_key FROM audit_logs
         WHERE discord_event_key IN ('reset:utf8-before', 'reset:utf8-after')
         ORDER BY discord_event_key",
    )
    .fetch_all(&alt_pool)
    .await
    .unwrap();
    assert_eq!(recovered, ["reset:utf8-after", "reset:utf8-before"]);

    // Saturated pool must spill within the 1s begin timeout instead of blocking for 20s.
    let saturated = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(20))
        .connect(&db.database_url)
        .await
        .unwrap();
    let held = saturated.acquire().await.unwrap();
    let started = Instant::now();
    let outcome = crate::db::discord_audit::stage(
        &saturated,
        crate::db::discord_audit::Event {
            key: "reset:pool-saturated",
            entity_type: "session",
            entity_id: "sess-pool-saturated",
            action: "reset",
            actor: &owner,
            detail: serde_json::json!({"channel_id": "1003", "command": "/clear", "outcome": "partial"}),
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome, crate::db::discord_audit::StageOutcome::Spooled);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "saturated pool spilled too slowly: {:?}",
        started.elapsed()
    );
    drop(held);
    crate::db::discord_audit::publish_pending(&saturated, None)
        .await
        .unwrap();
    let sat_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_logs WHERE discord_event_key = 'reset:pool-saturated'",
    )
    .fetch_one(&saturated)
    .await
    .unwrap();
    assert_eq!(sat_count, 1);

    saturated.close().await;
    alt_pool.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn discord_audit_spool_recovers_with_implicit_and_explicit_database_pg() {
    use crate::db::discord_audit::{self, Event};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use sqlx::{AssertSqlSafe, postgres::PgPoolOptions};

    await_within(
        async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let admin = db.connect_and_migrate().await;
            let mut url = url::Url::parse(&db.database_url).unwrap();
            let role = url.path().trim_start_matches('/').to_owned();
            let password = uuid::Uuid::new_v4().simple().to_string();
            sqlx::raw_sql(AssertSqlSafe(format!(
                "CREATE ROLE {role} LOGIN PASSWORD '{password}';
             GRANT USAGE ON SCHEMA public TO {role};
             GRANT USAGE ON SEQUENCE audit_logs_id_seq TO {role};
             GRANT SELECT, INSERT, UPDATE ON audit_logs TO {role};"
            )))
            .execute(&admin)
            .await
            .unwrap();
            url.set_username(&role).unwrap();
            url.set_password(Some(&password)).unwrap();
            let explicit = PgPoolOptions::new()
                .max_connections(1)
                .connect(url.as_str())
                .await
                .unwrap();
            url.set_path("");
            let implicit_options = {
                let _database =
                    crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("PGDATABASE");
                url.as_str()
                    .parse::<sqlx::postgres::PgConnectOptions>()
                    .unwrap()
            };
            let implicit = PgPoolOptions::new()
                .max_connections(1)
                .connect_with(implicit_options)
                .await
                .unwrap();
            for (writer, reader, key) in [
                (&implicit, &explicit, "inject:implicit-db"),
                (&explicit, &implicit, "inject:explicit-db"),
            ] {
                let intent = discord_audit::record_intent(writer, Event {
                key,
                entity_type: "channel",
                entity_id: "1001",
                action: "inject",
                actor: "api:loopback",
                detail: serde_json::json!({"channel_id": "1001", "outcome": "post_attempted"}),
            }).await.unwrap();
                drop(intent);
                discord_audit::publish_pending(reader, None).await.unwrap();
                let count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM audit_logs WHERE discord_event_key = $1",
                )
                .bind(key)
                .fetch_one(reader)
                .await
                .unwrap();
                assert_eq!(count, 1, "recovered {key}");
            }

            implicit.close().await;
            explicit.close().await;
            sqlx::raw_sql(AssertSqlSafe(format!(
                "DROP OWNED BY {role}; DROP ROLE {role}"
            )))
            .execute(&admin)
            .await
            .unwrap();
            admin.close().await;
            db.drop().await;
        },
        WAIT_CAP,
    )
    .await;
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

/// Without a pool the clear still commits through both entries; the skipped boundary is warned.
#[tokio::test]
async fn a_clear_without_a_pool_commits_and_warns_through_both_entries_pg() {
    let rig = Rig::start().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.settings.write().await.owner_user_id = Some(OWNER);
    shared.settings.write().await.provider = PROVIDER;
    let data = Data {
        shared,
        token: rig.data.token.clone(),
        provider: PROVIDER,
    };
    let rig = Rig { data, ..rig };
    for (n, entry) in [Entry::Slash, Entry::Text].into_iter().enumerate() {
        let (channel, _) = rig.channel(20 + n as u64, Fault::Clean).await;
        let replies = rig.clear(entry, channel).await;
        let expected = format!("{SESSION_CLEARED_RESPONSE}\n대기 메시지 1건을 비웠어요.\n{FAILED}");
        assert_eq!(replies, [expected], "{entry:?}");
        assert!(
            rig.shared()
                .mailbox(channel)
                .snapshot()
                .await
                .intervention_queue
                .is_empty()
        );
    }
    rig.finish().await;
}

mod safety_refusal_entry {
    use super::*;
    use crate::services::discord::shared_state::ChannelOwners;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use adk_discord::services::discord::{native_owners::ChannelOwner, safety_refusal_card};
    use std::sync::atomic::AtomicU64;

    const CARD: u64 = 900_001;
    static WAKE_CHANNEL: AtomicU64 = AtomicU64::new(0);

    fn activate(shared: &SharedData) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let singleton = crate::services::dcserver_singleton::acquire_for_tests(&root_path).unwrap();
        let namespace = format!("claude/{}", shared.token_hash);
        let active =
            ActivationRoot::activate(&singleton, &root_path, &namespace, || Ok(())).unwrap();
        assert!(
            shared
                .restart
                .native_channel_owners
                .set(ChannelOwners::new(active).unwrap())
                .is_ok()
        );
        root
    }

    fn body(call: &str) -> Value {
        serde_json::from_str(call.splitn(3, ' ').nth(2).unwrap_or_default()).unwrap_or_default()
    }

    async fn card(rig: &Rig, channel: ChannelId) -> (Arc<ChannelOwner>, uuid::Uuid) {
        let owner = rig
            .shared()
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .channel(channel.get())
            .await
            .unwrap();
        safety_refusal_card::record_refusal(Some(rig.ctx.http.clone()), channel, &owner, "first");
        safety_refusal_card::record_refusal(Some(rig.ctx.http.clone()), channel, &owner, "second");
        let id = await_within(
            async {
                loop {
                    for call in rig.api.take() {
                        if call.starts_with("POST ")
                            && call.contains(&format!("/channels/{channel}/messages "))
                        {
                            let payload = body(&call);
                            let rows = payload["components"][0]["components"].as_array().unwrap();
                            for node in rows {
                                let Some(buttons) = node["components"].as_array() else {
                                    continue;
                                };
                                for button in buttons {
                                    if let Some(id) = button["custom_id"]
                                        .as_str()
                                        .and_then(|id| id.strip_prefix("sr:"))
                                        .and_then(|id| id.strip_suffix(":continue"))
                                    {
                                        return uuid::Uuid::parse_str(id).unwrap();
                                    }
                                }
                            }
                        }
                    }
                    tokio::task::yield_now().await;
                }
            },
            WAIT_CAP,
        )
        .await;
        await_within(
            async {
                loop {
                    if safety_refusal_card::claim(&owner, id, MessageId::new(CARD)).is_some() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            },
            WAIT_CAP,
        )
        .await;
        (owner, id)
    }

    async fn click(
        rig: &Rig,
        channel: ChannelId,
        id: uuid::Uuid,
        action: &str,
        user: u64,
        message_id: u64,
    ) -> String {
        let mut message = discord_mock::user_message(message_id, "a card");
        message.channel_id = channel;
        let mut actor = message.author.clone();
        actor.id = UserId::new(user);
        let component = serde_json::from_value(serde_json::json!({
            "id":"940487400000042", "application_id":"940487400000003",
            "data":{"custom_id":format!("sr:{id}:{action}"), "component_type":2},
            "guild_id":message.guild_id, "channel_id":channel.to_string(),
            "token":"test-token", "version":1, "message":message,
            "locale":"ko", "entitlements":[], "attachment_size_limit":10485760, "user":actor
        }))
        .unwrap();
        let event = serenity::FullEvent::InteractionCreate {
            interaction: serenity::Interaction::Component(component),
        };
        Box::pin(crate::services::discord::router::handle_event(
            &rig.ctx, &event, &rig.data,
        ))
        .await
        .unwrap();
        let calls = rig.api.take();
        let callback = calls
            .iter()
            .find(|call| call.contains("/callback "))
            .expect("ack");
        assert_eq!(body(callback)["type"], 5);
        assert_eq!(body(callback)["data"]["flags"], 64);
        let reply = calls
            .iter()
            .find(|call| call.contains("/webhooks/"))
            .expect("edited ack");
        body(reply)["content"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn safety_refusal_component_wakes_continue_and_clears_selector_only_on_confirmed_clear_pg()
     {
        let mut rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
        Arc::get_mut(&mut rig.data.shared)
            .unwrap()
            .router_ports
            .owner_wake = |_, channel| {
            WAKE_CHANNEL.store(channel.get(), Ordering::SeqCst);
        };
        rig.shared().settings.write().await.allowed_user_ids.push(2);
        let _native = activate(rig.shared());

        let (channel, _) = rig.channel(45, Fault::Clean).await;
        let (_, id) = card(&rig, channel).await;
        assert!(
            click(&rig, channel, id, "continue", 2, CARD)
                .await
                .contains("소유자만")
        );
        assert!(
            click(&rig, channel, id, "clear", OWNER, CARD + 1)
                .await
                .contains("만료")
        );
        let other = ChannelId::new(channel.get() + 9);
        assert!(
            click(&rig, other, id, "continue", OWNER, CARD)
                .await
                .contains("만료")
        );
        assert_eq!(WAKE_CHANNEL.load(Ordering::SeqCst), 0);
        assert_eq!(rig.stored_selector(channel).await.as_deref(), Some("sid"));
        assert!(
            click(&rig, channel, id, "continue", OWNER, CARD)
                .await
                .contains("유지")
        );
        assert_eq!(WAKE_CHANNEL.swap(0, Ordering::SeqCst), channel.get());
        assert_eq!(rig.stored_selector(channel).await.as_deref(), Some("sid"));
        assert_eq!(
            rig.shared()
                .mailbox(channel)
                .snapshot()
                .await
                .intervention_queue
                .len(),
            1
        );
        assert!(
            click(&rig, channel, id, "continue", OWNER, CARD)
                .await
                .contains("만료")
        );
        assert_eq!(WAKE_CHANNEL.load(Ordering::SeqCst), 0);

        let (channel, _) = rig.channel(46, Fault::Clean).await;
        let (_, id) = card(&rig, channel).await;
        assert!(
            click(&rig, channel, id, "clear", OWNER, CARD)
                .await
                .contains(SESSION_CLEARED_RESPONSE)
        );
        assert_eq!(rig.stored_selector(channel).await, None);
        assert!(
            rig.shared()
                .mailbox(channel)
                .snapshot()
                .await
                .intervention_queue
                .is_empty()
        );
        assert!(
            click(&rig, channel, id, "clear", OWNER, CARD)
                .await
                .contains("만료")
        );
        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE action = 'reset'
             AND detail->>'reason' = 'safety_refusal_card' AND detail->>'outcome' = 'cleared'",
        )
        .fetch_one(&rig.pool)
        .await
        .unwrap();
        assert_eq!(audited, 1);
        rig.finish().await;
    }

    #[tokio::test]
    async fn stale_safety_clear_waiter_keeps_replacement_selector_and_input_pg() {
        let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
        let _native = activate(rig.shared());
        for (offset, hold_driver) in [false, true].into_iter().enumerate() {
            let (channel, _) = rig.channel(55 + offset as u64, Fault::Clean).await;
            let (owner, id) = card(&rig, channel).await;
            let guard = if hold_driver {
                owner.clear_driver.clone().lock_owned().await
            } else {
                rig.shared()
                    .session_transition_locks
                    .acquire(channel)
                    .await
                    .unwrap()
            };
            let clicked = click(&rig, channel, id, "clear", OWNER, CARD);
            let reset_then_replace = async {
                loop {
                    if safety_refusal_card::claim(&owner, id, MessageId::new(CARD)).is_none() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                safety_refusal_card::reset(Some(rig.ctx.http.clone()), channel, &owner);
                sqlx::query(
                    "UPDATE sessions SET claude_session_id = 'replacement' WHERE session_key = $1",
                )
                .bind(rig.key(channel).await)
                .execute(&rig.pool)
                .await
                .unwrap();
                let mailbox = rig.shared().mailbox(channel);
                let new_id = MessageId::new(channel.get() + 22);
                assert!(
                    mailbox
                        .enqueue(input(new_id, 7), rig.persistence())
                        .await
                        .enqueued
                );
                drop(guard);
                new_id
            };
            let (reply, new_id) = await_within(
                async { tokio::join!(clicked, reset_then_replace) },
                WAIT_CAP,
            )
            .await;
            assert!(reply.contains("만료"), "held driver={hold_driver}: {reply}");
            assert_eq!(
                rig.stored_selector(channel).await.as_deref(),
                Some("replacement")
            );
            let snapshot = rig.shared().mailbox(channel).snapshot().await;
            assert!(
                snapshot
                    .intervention_queue
                    .iter()
                    .any(|item| item.source_message_ids.contains(&new_id))
            );
        }
        let audited: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE detail->>'reason' = 'safety_refusal_card'",
        )
        .fetch_one(&rig.pool)
        .await
        .unwrap();
        assert_eq!(audited, 0);
        rig.finish().await;
    }

    #[tokio::test]
    async fn safety_refusal_card_expires_on_confirmed_slash_and_text_clear_but_not_partial_pg() {
        let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
        let _native = activate(rig.shared());

        for (n, entry) in [Entry::Slash, Entry::Text].into_iter().enumerate() {
            let (channel, _) = rig.channel(47 + n as u64, Fault::Clean).await;
            let (owner, id) = card(&rig, channel).await;
            assert!(rig.clear(entry, channel).await[0].contains(SESSION_CLEARED_RESPONSE));
            assert!(safety_refusal_card::claim(&owner, id, MessageId::new(CARD)).is_none());
        }
        let (channel, _) = rig.channel(49, Fault::Publish(2)).await;
        let (owner, id) = card(&rig, channel).await;
        let reply = click(&rig, channel, id, "clear", OWNER, CARD).await;
        assert!(reply.contains("확인하지 못했어요"));
        assert!(!reply.contains(SESSION_CLEARED_RESPONSE));
        assert!(safety_refusal_card::claim(&owner, id, MessageId::new(CARD)).is_some());
        sqlx::query("UPDATE sessions SET claude_session_id = 'replacement' WHERE session_key = $1")
            .bind(rig.key(channel).await)
            .execute(&rig.pool)
            .await
            .unwrap();
        rig.shared()
            .core
            .lock()
            .await
            .sessions
            .get_mut(&channel)
            .unwrap()
            .session_id = Some("sid".into());
        let new_id = MessageId::new(channel.get() + 23);
        assert!(
            rig.shared()
                .mailbox(channel)
                .enqueue(input(new_id, 7), rig.persistence())
                .await
                .enqueued
        );
        assert!(
            click(&rig, channel, id, "clear", OWNER, CARD)
                .await
                .contains("만료")
        );
        assert_eq!(
            rig.stored_selector(channel).await.as_deref(),
            Some("replacement")
        );
        let snapshot = rig.shared().mailbox(channel).snapshot().await;
        assert!(
            snapshot
                .intervention_queue
                .iter()
                .any(|item| item.source_message_ids.contains(&new_id))
        );

        let shared = crate::services::discord::make_shared_data_for_tests();
        shared.settings.write().await.owner_user_id = Some(OWNER);
        shared.settings.write().await.provider = ProviderKind::Claude;
        let _no_pg_native = activate(&shared);
        let data = Data {
            shared,
            token: rig.data.token.clone(),
            provider: ProviderKind::Claude,
        };
        let rig = Rig { data, ..rig };
        for (n, entry) in [Entry::Slash, Entry::Text].into_iter().enumerate() {
            let (channel, _) = rig.channel(50 + n as u64, Fault::Clean).await;
            let (owner, id) = card(&rig, channel).await;
            assert!(rig.clear(entry, channel).await[0].contains(FAILED));
            assert!(safety_refusal_card::claim(&owner, id, MessageId::new(CARD)).is_some());
        }
        rig.finish().await;
    }
}
