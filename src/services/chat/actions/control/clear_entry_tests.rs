#![cfg(unix)]

#[cfg(test)]
mod clear_paths;

use crate::services::chat::status::test_support::queued_for_process;
use crate::services::session_host;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::domain::ids::{ChannelId, MessageId, UserId};
use poise::serenity_prelude as serenity;
use serde_json::Value;

use super::super::SESSION_CLEARED_RESPONSE;
use super::clear_audit::{ClearCommand, failure_reply};
use super::clear_persist_failure_tests::fail_queue_writes;
use super::clear_persist_failure_tests::{Trap, trap_boundary_writes};
use crate::domain::provider::ProviderKind;
use crate::services::chat::host_defer_gate::tests::{map_channel, postgres};
use crate::services::chat::outbound::channel::turn_io;
use crate::services::chat::runtime_store::rename_fault;
use crate::services::chat::terminal::relay_e2e::discord_mock;
use crate::services::chat::test_fixtures::{GatewayEvent, recorder::Recorder};
use crate::services::chat::{Data, SharedData};
use crate::services::provider::CancelToken;
use crate::services::provider::cancel_token_cleanup::authority::TmuxBinding;
use crate::services::turn_orchestrator::test_support::admit_v2_fixture;
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, Intervention, QueuePersistenceContext,
    registry_purge::MailboxPurgeOutcome,
};

const OWNER: u64 = 1;
const PROVIDER: ProviderKind = ProviderKind::Antigravity;
const FAILED: &str = "⚠️ 일부 저장은 한 번 더 시도해도 실패했어요. 재시작 후 버린 글이나 이전 세션이 복원될 수 있어요.";
const LANDED: &str = "⚠️ 일부 저장은 첫 실패 후 재시도로 마쳤어요.";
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
    _switch: Option<crate::config_live_reload::TestLiveGuard>,
    _root: crate::config::TestRuntimeRootGuard,
}

impl Rig {
    async fn start() -> Self {
        Self::start_with_api(Recorder::start().await, PROVIDER).await
    }

    async fn switching() -> Self {
        let mut rig = Self::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
        rig._switch = Some(crate::config_live_reload::enable_channel_ai_switch_for_test());
        rig
    }

    async fn start_with_api(api: Recorder, provider: ProviderKind) -> Self {
        let root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let (db, pool) = postgres().await;
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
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
            _switch: None,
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
        let root = crate::services::chat::runtime_store::discord_pending_queue_root().unwrap();
        let name = format!("{}.{extension}", channel.get());
        root.join(self.data.provider.as_str())
            .join(&self.shared().token_hash)
            .join(name)
    }

    async fn key(&self, channel: ChannelId) -> String {
        let key = crate::services::chat::adk_session::build_adk_session_key;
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
            let start = crate::services::chat::mailbox_try_start_turn;
            let id = MessageId::new(channel.get() + 4);
            assert!(start(self.shared(), channel, active.clone(), owner, id).await);
            crate::services::chat::increment_global_active(self.shared(), "other channel");
            crate::services::chat::increment_global_active(self.shared(), "cleared turn");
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
        let arm = crate::services::chat::catch_up::fixtures::arm_catch_up_retry_for_tests;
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
        let message = MessageId::new(channel.get() + 3);
        let command = match entry {
            Entry::Slash => ClearCommand::Slash(60163003),
            Entry::Text => ClearCommand::Text(message.get()),
        };
        let io = turn_io(&self.ctx.http);
        let cleared = command.clear_all(&io, &self.data, channel, UserId::new(OWNER), false);
        let reply = match Box::pin(cleared).await {
            Ok(report) if entry == Entry::Text => report.excluding(message).reply(),
            Ok(report) => report.reply(),
            Err(error) => failure_reply(&error),
        };
        let posted = self.api.take().into_iter().filter_map(|call| {
            let (_, body) = call.split_once(' ')?.1.split_once(' ')?;
            let body: Value = serde_json::from_str(body).ok()?;
            let content = body["content"]
                .as_str()
                .or(body["data"]["content"].as_str());
            content.map(str::to_owned)
        });
        posted.chain([reply]).collect()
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
                !replies[0].contains("대기 중인 글 2개를 비웠어요."),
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
            let notice = format!("{SESSION_CLEARED_RESPONSE}\n대기 중인 글 2개를 비웠어요.");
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
async fn one_channel_clear_leaves_offline_sessions_alone_pg() {
    use crate::db::agents::{answering, background, channel_snapshot, resolve_channel_ai, visible};
    let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
    let channel = ChannelId::new(900_000_000_125_510_001);
    let id = channel.get();
    map_channel(rig.shared(), channel, "one-clear").await;
    visible(&rig.pool, id, "claude", &[id + 10], None)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sessions (session_key, provider, channel_id, thread_channel_id, status, raw_provider_session_id)
        VALUES ('offline','codex',$1,NULL,'idle','old'), ('child','codex',$1,$2,'awaiting_bg','child'),
               ('sibling','codex',$1,$3,'turn_active','sibling')")
        .bind(id.to_string()).bind((id+1).to_string()).bind((id+2).to_string()).execute(&rig.pool).await.unwrap();
    assert!(
        crate::db::agents::has_open_session(&rig.pool, id, "codex")
            .await
            .unwrap()
    );
    rig.clear(Entry::Text, channel).await;
    assert_eq!(
        channel_snapshot(&rig.pool, id).await.unwrap()["floor"],
        id + 3
    );
    assert!(
        crate::db::agents::has_open_session(&rig.pool, id, "codex")
            .await
            .unwrap()
    );
    crate::db::dispatched_sessions::reset_provider_session_pg(&rig.pool, "offline", true)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !crate::db::agents::has_open_session(&rig.pool, id, "codex")
            .await
            .unwrap()
    );
    assert!(background(&rig.pool, id + 1, "codex").await.unwrap());
    assert!(!background(&rig.pool, id, "codex").await.unwrap());
    assert!(answering(&rig.pool, id + 2, "codex").await.unwrap());
    assert!(!answering(&rig.pool, id, "codex").await.unwrap());
    resolve_channel_ai(
        &rig.pool,
        id,
        id,
        &ProviderKind::Claude,
        None,
        Some(id + 10),
    )
    .await
    .unwrap();
    assert_eq!(
        channel_snapshot(&rig.pool, id).await.unwrap()["floor"],
        id + 3
    );
    rig.clear(Entry::Slash, channel).await;
    resolve_channel_ai(&rig.pool, id, id, &ProviderKind::Claude, None, Some(id + 5))
        .await
        .unwrap();
    assert_eq!(
        channel_snapshot(&rig.pool, id).await.unwrap()["floor"],
        id + 3
    );
    rig.finish().await;
}

#[tokio::test]
async fn clear_stops_background_and_starts_next_input_by_default_pg() {
    use crate::services::chat::{
        mailbox_finish_turn, mailbox_try_start_turn, mailbox_try_start_turn_kinded,
        ready_gateway_for_test,
    };
    use crate::services::turn_orchestrator::ActiveTurnKind;
    let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
    let shared = rig.shared();
    ready_gateway_for_test(shared, rig.ctx.clone());
    let channel = ChannelId::new(900_000_000_125_511_002);
    map_channel(shared, channel, "clear-background").await;
    assert_eq!(
        crate::db::agents::channel_switchable(&[], None),
        Some(false)
    );
    let token = Arc::new(CancelToken::new());
    assert!(
        mailbox_try_start_turn_kinded(
            shared,
            channel,
            token.clone(),
            UserId::new(OWNER),
            MessageId::new(channel.get() + 1),
            ActiveTurnKind::Background,
        )
        .await
    );
    rig.clear(Entry::Slash, channel).await;
    assert!(token.cancelled.load(Ordering::SeqCst));
    assert!(shared.ready_for_input(channel, true).await);
    assert!(
        mailbox_try_start_turn(
            shared,
            channel,
            Arc::new(CancelToken::new()),
            UserId::new(OWNER),
            MessageId::new(channel.get() + 2)
        )
        .await
    );
    mailbox_finish_turn(shared, &ProviderKind::Claude, channel).await;
    rig.finish().await;
}

#[tokio::test]
async fn one_channel_clear_finishes_after_background_before_next_input_pg() {
    use crate::services::chat::{
        mailbox_finish_turn, mailbox_try_start_turn_kinded, ready_gateway_for_test,
    };
    use crate::services::turn_orchestrator::ActiveTurnKind;
    let rig = Rig::switching().await;
    let shared = rig.shared();
    ready_gateway_for_test(shared, rig.ctx.clone());
    let channel = ChannelId::new(900_000_000_125_511_001);
    map_channel(shared, channel, "after-background").await;
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, channel_id, status, claude_session_id)
        VALUES ($1, 'claude', $2, 'idle', 'previous')",
    )
    .bind(rig.key(channel).await)
    .bind(channel.to_string())
    .execute(&rig.pool)
    .await
    .unwrap();
    let token = Arc::new(CancelToken::new());
    assert!(
        mailbox_try_start_turn_kinded(
            shared,
            channel,
            token.clone(),
            UserId::new(OWNER),
            MessageId::new(channel.get() + 1),
            ActiveTurnKind::Background
        )
        .await
    );
    rig.clear(Entry::Text, channel).await;
    crate::db::agents::visible(
        &rig.pool,
        channel.get(),
        "claude",
        &[channel.get() + 4],
        Some(17),
    )
    .await
    .unwrap();
    let before = crate::db::agents::channel_snapshot(&rig.pool, channel.get())
        .await
        .unwrap();
    assert_eq!(before["floor"], channel.get() + 3);
    assert_eq!(before["last"], channel.get() + 4);
    assert!(!token.cancelled.load(Ordering::SeqCst));
    assert_eq!(before["reset"]["claude"], true);
    let check_previous = async || {
        use crate::db::session_transcripts::fetch_recent_channel_prompt_context;
        let key = channel.to_string();
        let (_, boundary) = fetch_recent_channel_prompt_context(&rig.pool, &key, 3)
            .await
            .unwrap();
        let previous = boundary.unwrap().previous_session.unwrap();
        assert_eq!(previous.provider, "claude");
        assert_eq!(previous.session_id, "previous");
    };
    check_previous().await;
    assert!(!shared.ready_for_input(channel, true).await);
    assert_eq!(
        rig.stored_selector(channel).await.as_deref(),
        Some("previous")
    );
    mailbox_finish_turn(shared, &ProviderKind::Claude, channel).await;
    assert!(shared.ready_for_input(channel, true).await);
    assert_eq!(rig.stored_selector(channel).await, None);
    let after = crate::db::agents::channel_snapshot(&rig.pool, channel.get())
        .await
        .unwrap();
    assert_eq!(after["floor"], before["floor"]);
    assert_eq!(after["last"], before["last"]);
    assert_eq!(after["reset"]["claude"], false);
    check_previous().await;
    rig.finish().await;
}

#[tokio::test]
async fn clear_closes_a_recorded_connection_once_its_background_work_ends_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::agy_acp::relay::launch::{
        prompt_recorded,
        recorded_fixture::{Observation, TestRelay},
    };
    use crate::services::chat::ready_gateway_for_test;
    use crate::services::session_host::thread_host::DIRECT_FOR_TEST;
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    const AGENT: &str = r#"while IFS= read -r frame; do
  id=${frame#'{"id":'}; id=${id%%,*}
  reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$1"; }
  update() { printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","update":%s}}\n' "$1"; }
  case "$frame" in
    *'"method":"initialize"'*) reply '{"protocolVersion":1,"agentInfo":{"name":"@agentclientprotocol/claude-agent-acp"},"agentCapabilities":{"sessionCapabilities":{"resume":{},"systemPrompt":{}}}}' ;;
    *'"method":"session/new"'*) reply '{"sessionId":"7c9e6679-7425-40de-944b-e07fc1f90ae7","configOptions":[{"id":"mode","currentValue":"bypassPermissions"}]}' ;;
    *'"method":"session/prompt"'*)
      update '{"sessionUpdate":"async_task_spawned","asyncTaskId":"build","name":"make","taskType":"shell"}'
      update '{"sessionUpdate":"agent_message_chunk","messageId":"m1","content":{"type":"text","text":"started"}}'
      reply '{"stopReason":"end_turn"}'
      ( until [ -e "$1" ]; do sleep 0.05; done
        update '{"sessionUpdate":"async_task_state_update","asyncTaskId":"build","state":"completed"}' ) & ;;
  esac
done"#;
    let rig = Rig::switching().await;
    let hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let shared = rig.shared();
    ready_gateway_for_test(shared, rig.ctx.clone());
    let channel = ChannelId::new(900_000_000_125_511_003);
    map_channel(shared, channel, "recorded-background").await;
    DIRECT_FOR_TEST.lock().unwrap().insert(channel.get());
    let key = rig.key(channel).await;
    let owner = crate::services::turn_host::expected_owner(
        &ProviderKind::Claude,
        channel.get(),
        Some(&key),
    )
    .unwrap();
    let root = tempfile::tempdir_in(&owner.runtime_root).unwrap();
    let finished = root.path().join("finished");
    let mut plan = TestRelay::plan();
    plan.owner = owner.clone();
    plan.logical_channel = channel.get();
    let mut relay = TestRelay::start_approved(
        root.path(),
        &crate::services::agy_acp::Launch {
            program: "/bin/sh".into(),
            resolution: None,
            args: ["-c", AGENT, "agent", finished.to_str().unwrap()]
                .map(str::to_owned)
                .into(),
            cwd: root.path().into(),
            env: Vec::new(),
            unset_env: Vec::new(),
        },
        plan,
        None,
    );
    let gate = crate::services::tui_o::ownership::gate("claude");
    let mut seen = Observation::default();
    prompt_recorded(
        &relay.launch,
        relay.request(None),
        (gate.as_ref(), gate.acquired()),
        &mut seen,
    )
    .await
    .unwrap();
    let header = relay.launch.header();
    let mut record = test_support::record(
        &owner,
        &header.execution_nonce.simple().to_string(),
        HostedState::Bound,
    );
    record.direct = true;
    record.location = None;
    record.expected.as_mut().unwrap().root.pid = 2_000_000_000;
    record.source_ref.initial_source = Some(format!(
        "{}:{}",
        header.log_id,
        relay.launch.dir().display()
    ));
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash,
            channel_id, hosted_execution, raw_provider_session_id, claude_session_id)
         VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4, 'previous', 'previous')",
    )
    .bind(&key)
    .bind(&shared.token_hash)
    .bind(channel.to_string())
    .bind(test_support::wire(&record))
    .execute(&rig.pool)
    .await
    .unwrap();

    rig.clear(Entry::Text, channel).await;
    assert!(!shared.ready_for_input(channel, true).await);
    assert!(!relay.running.is_finished());
    assert_eq!(
        rig.stored_selector(channel).await.as_deref(),
        Some("previous")
    );

    std::fs::write(&finished, "").unwrap();
    poll_within(
        async || {
            let ready = shared.ready_for_input(channel, true).await;
            ready.then_some(()).ok_or("still waiting".into())
        },
        WAIT_CAP,
        "the cleared connection is released",
    )
    .await
    .unwrap();
    await_within(&mut relay.running, WAIT_CAP)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rig.stored_selector(channel).await, None);
    DIRECT_FOR_TEST.lock().unwrap().remove(&channel.get());
    drop(hosts);
    rig.finish().await;
}

pub async fn discord_clear_audits_verified_actor_once_pg(handle: GatewayEvent) {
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
                message.channel_id = crate::services::chat::ids::sdk_channel(text_channel);
                message.author.id = crate::services::chat::ids::sdk_user(author);
                let event = serenity::FullEvent::Message {
                    new_message: message,
                };
                handle(&rig.ctx, &event, &rig.data)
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
        assert!(mailbox.snapshot().await.v2_queue.is_some_and(|(depth, _)| depth == 0));
        let restarted = ChannelMailboxRegistry::default().handle(channel);
        restarted.v2_ensure_channel(&rig.persistence(), channel).await.unwrap();
        assert!(restarted.snapshot().await.v2_queue.is_some_and(|(depth, _)| depth == 0));

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_logs WHERE action = 'reset'")
            .fetch_one(&rig.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        sqlx::query("DROP TRIGGER delay_clear_audit ON audit_logs")
            .execute(&rig.pool)
            .await
            .unwrap();
        crate::db::discord_audit::publish_pending(crate::config::runtime_root, &rig.pool, None).await.unwrap();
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
    let seen_lookups = AtomicUsize::new(0);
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
    let active = Arc::new(CancelToken::new());
    assert!(
        crate::services::chat::mailbox_try_start_turn(
            rig.shared(),
            outage_channel,
            active.clone(),
            UserId::new(OWNER),
            MessageId::new(outage_channel.get() + 4),
        )
        .await
    );
    crate::services::chat::increment_global_active(rig.shared(), "outage clear turn");
    for (offset, author) in [(1, 7), (2, 8)] {
        assert!(
            admit_v2_fixture(
                &rig.shared().mailbox(outage_channel),
                outage_channel,
                input(MessageId::new(outage_channel.get() + offset), author),
                &rig.persistence()
            )
            .await
            .is_ok()
        );
    }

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
    assert!(snapshot.v2_queue.is_some_and(|(depth, _)| depth == 0));
    assert!(snapshot.cancel_token.is_none());
    assert_eq!(rig.stored_selector(outage_channel).await, None);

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

    let transient_key = super::provider_reset::build_fallback_session_key_for_clear(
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
        admit_v2_fixture(
            &rig.shared().mailbox(transient_channel),
            transient_channel,
            input(MessageId::new(transient_channel.get() + 1), 9),
            &rig.persistence()
        )
        .await
        .is_ok()
    );
    trap_boundary_writes(&rig.pool, Trap::Every).await;
    let replies = rig.clear(Entry::Slash, transient_channel).await;
    trap_boundary_writes(&rig.pool, Trap::Off).await;
    assert_eq!(replies.len(), 1);
    assert!(replies[0].starts_with(SESSION_CLEARED_RESPONSE));
    assert!(replies[0].contains(FAILED));
    let transient_selector: Option<String> =
        sqlx::query_scalar("SELECT claude_session_id FROM sessions WHERE session_key = $1")
            .bind(&transient_key)
            .fetch_one(&rig.pool)
            .await
            .unwrap();
    assert_eq!(transient_selector, None);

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
        admit_v2_fixture(
            &rig.shared().mailbox(locked_sessions_channel),
            locked_sessions_channel,
            input(MessageId::new(locked_sessions_channel.get() + 1), 10),
            &rig.persistence()
        )
        .await
        .is_ok()
    );
    let mut sessions_lock_tx = locker.begin().await.unwrap();
    sqlx::query("LOCK TABLE sessions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *sessions_lock_tx)
        .await
        .unwrap();
    let locked_clear = rig.clear(Entry::Slash, locked_sessions_channel);
    let verify_discard_while_locked = async {
        crate::test_support::wait::poll_within(
            async || {
                let live = rig.shared().mailbox(locked_sessions_channel);
                if !matches!(live.snapshot().await.v2_queue, Some((0, _))) {
                    return Err("live v2 queue not empty or unavailable".into());
                }
                let restart = ChannelMailboxRegistry::default().handle(locked_sessions_channel);
                restart
                    .v2_ensure_channel(&rig.persistence(), locked_sessions_channel)
                    .await
                    .unwrap();
                matches!(restart.snapshot().await.v2_queue, Some((0, _)))
                    .then_some(())
                    .ok_or_else(|| "persisted v2 queue not empty or unavailable".into())
            },
            std::time::Duration::from_secs(5),
            "clear discards both queues while sessions is locked",
        )
        .await
        .unwrap();
        sessions_lock_tx.rollback().await.unwrap();
    };
    let (locked_replies, ()) = tokio::join!(locked_clear, verify_discard_while_locked);
    assert_eq!(locked_replies.len(), 1);
    assert!(locked_replies[0].starts_with(SESSION_CLEARED_RESPONSE));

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
        admit_v2_fixture(
            &rig.shared().mailbox(row_locked_channel),
            row_locked_channel,
            input(MessageId::new(row_locked_channel.get() + 1), 11),
            &rig.persistence()
        )
        .await
        .is_ok()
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
            admit_v2_fixture(
                &rig.shared().mailbox(lock_contended_channel),
                lock_contended_channel,
                input(
                    MessageId::new(lock_contended_channel.get() + offset),
                    author
                ),
                &rig.persistence()
            )
            .await
            .is_ok()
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
            .v2_queue
            .is_some_and(|(depth, _)| depth == 0)
    );
    let contended_restart = ChannelMailboxRegistry::default().handle(lock_contended_channel);
    contended_restart
        .v2_ensure_channel(&rig.persistence(), lock_contended_channel)
        .await
        .unwrap();
    assert!(
        contended_restart
            .snapshot()
            .await
            .v2_queue
            .is_some_and(|(depth, _)| depth == 0)
    );
    contended_tx.rollback().await.unwrap();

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
        crate::db::discord_audit::publish_pending(crate::config::runtime_root, &restarted, None),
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

    crate::db::discord_audit::publish_pending(crate::config::runtime_root, &restarted, None)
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

    let owner = OWNER.to_string();
    let partial = serde_json::json!({"command": "/clear", "outcome": "partial"});
    let cleared = serde_json::json!({"command": "/clear", "outcome": "cleared"});
    crate::db::discord_audit::stage(
        crate::config::runtime_root,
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
    crate::db::discord_audit::publish_pending(
        crate::config::runtime_root,
        &restarted,
        Some("reset:partial-published"),
    )
    .await
    .unwrap();
    crate::db::discord_audit::stage(
        crate::config::runtime_root,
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
    crate::db::discord_audit::publish_pending(crate::config::runtime_root, &restarted, None)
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
    crate::db::discord_audit::stage(
        crate::config::runtime_root,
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
    crate::db::discord_audit::publish_pending(
        crate::config::runtime_root,
        &restarted,
        Some("reset:partial-published"),
    )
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

    let mut lock_for_spool = locker.begin().await.unwrap();
    sqlx::query("LOCK TABLE audit_logs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock_for_spool)
        .await
        .unwrap();
    let spill_limit = std::time::Duration::from_millis(1_900);
    let spooled_started = std::time::Instant::now();
    let stage = crate::db::discord_audit::stage(
        crate::config::runtime_root,
        &restarted,
        crate::db::discord_audit::Event {
            key: "reset:live-spool-on-lock",
            entity_type: "session",
            entity_id: "sess-live-spool",
            action: "reset",
            actor: &owner,
            detail: partial,
        },
    );
    let spooled_outcome = crate::test_support::wait::await_within(stage, spill_limit)
        .await
        .unwrap();
    assert_eq!(
        spooled_outcome,
        crate::db::discord_audit::StageOutcome::Spooled
    );
    assert!(
        spooled_started.elapsed() < spill_limit,
        "live stage with writable spool must spill within lock timeout, took {:?}",
        spooled_started.elapsed()
    );
    lock_for_spool.rollback().await.unwrap();
    crate::db::discord_audit::publish_pending(
        crate::config::runtime_root,
        &restarted,
        Some("reset:live-spool-on-lock"),
    )
    .await
    .unwrap();

    let mut held_lock = locker.begin().await.unwrap();
    sqlx::query("LOCK TABLE audit_logs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held_lock)
        .await
        .unwrap();
    let inject_buffered = crate::test_support::wait::await_within(
        crate::db::discord_audit::stage(
            crate::config::runtime_root,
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
    crate::db::discord_audit::publish_pending(crate::config::runtime_root, &restarted, None)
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
    crate::db::discord_audit::publish_pending(crate::config::runtime_root, &restarted, None)
        .await
        .unwrap();
    sqlx::raw_sql(
        "DROP TRIGGER delay_and_reject_compact_keep2 ON audit_logs;
         DROP FUNCTION delay_and_reject_compact_keep2();",
    )
    .execute(&restarted)
    .await
    .unwrap();
    crate::db::discord_audit::publish_pending(crate::config::runtime_root, &restarted, None)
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

    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = OWNER.to_string();

    sqlx::query(
        "ALTER TABLE audit_logs ADD CONSTRAINT reject_reset_utf8 CHECK (action <> 'reset') NOT VALID",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        crate::db::discord_audit::stage(crate::config::runtime_root,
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
    let [spool_file]: [_; 1] = std::fs::read_dir(root.path().join("runtime/discord_audit_spool"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect::<Vec<_>>()
        .try_into()
        .expect("one audit spool before the interrupted write");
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
        crate::db::discord_audit::stage(crate::config::runtime_root,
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
    crate::db::discord_audit::publish_pending(crate::config::runtime_root, &alt_pool, None)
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

    let saturated = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(20))
        .connect(&db.database_url)
        .await
        .unwrap();
    let held = saturated.acquire().await.unwrap();
    let started = Instant::now();
    let outcome = crate::db::discord_audit::stage(crate::config::runtime_root,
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
    crate::db::discord_audit::publish_pending(crate::config::runtime_root, &saturated, None)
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
            let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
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
                let intent = discord_audit::record_intent(crate::config::runtime_root, writer, Event {
                key,
                entity_type: "channel",
                entity_id: "1001",
                action: "inject",
                actor: "api:loopback",
                detail: serde_json::json!({"channel_id": "1001", "outcome": "post_attempted"}),
            }).await.unwrap();
                drop(intent);
                discord_audit::publish_pending(crate::config::runtime_root, reader, None).await.unwrap();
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
            "{SESSION_CLEARED_RESPONSE}\n대기 중인 글 2개를 비웠어요.\n⚠️ 이전 세션 프로세스 종료를 확인하지 못했어요."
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

#[tokio::test]
async fn a_clear_without_a_pool_commits_and_warns_through_both_entries_pg() {
    let rig = Rig::start().await;
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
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
        let expected =
            format!("{SESSION_CLEARED_RESPONSE}\n대기 중인 글 2개를 비웠어요.\n{FAILED}");
        assert_eq!(replies, [expected], "{entry:?}");
        assert!(
            rig.shared()
                .mailbox(channel)
                .snapshot()
                .await
                .v2_queue
                .is_some_and(|(depth, _)| depth == 0)
        );
        let read = crate::services::turn_orchestrator::read_channel_queue;
        let saved = read(&PROVIDER, &rig.shared().token_hash, channel).unwrap();
        assert!(!saved.is_some_and(|queue| queue.holds_input()), "{entry:?}");
    }
    rig.finish().await;
}

pub mod safety_refusal_choice {
    use super::*;
    use crate::services::chat::safety_refusal_card::refused;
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

    async fn click(
        rig: &Rig,
        channel: ChannelId,
        custom_id: &str,
        user: u64,
        handle: GatewayEvent,
    ) -> String {
        let mut message = discord_mock::user_message(900_001, "card");
        message.channel_id = crate::services::chat::ids::sdk_channel(channel);
        let mut actor = message.author.clone();
        actor.id = serenity::UserId::new(user);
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
        handle(&rig.ctx, &event, &rig.data).await.unwrap();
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

    pub async fn owner_choice_controls_the_session_once_pg(handle: GatewayEvent) {
        let mut rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
        let hosting = ForcedHosting::non_terminal("claude");
        let shared = Arc::get_mut(&mut rig.data.shared).unwrap();
        shared.owner_wake = |_, channel| WOKEN.store(channel.get(), Ordering::SeqCst);
        rig.shared().settings.write().await.allowed_user_ids.push(2);

        let (kept, _) = rig.channel(45, Fault::Clean).await;
        let [_, proceed] = card(&rig, kept).await;
        assert!(
            click(&rig, kept, &proceed, 2, handle)
                .await
                .contains("소유자만")
        );
        assert_eq!(WOKEN.load(Ordering::SeqCst), 0);
        assert!(
            click(&rig, kept, &proceed, OWNER, handle)
                .await
                .contains("유지")
        );
        assert_eq!(WOKEN.swap(0, Ordering::SeqCst), kept.get());
        assert_eq!(rig.stored_selector(kept).await.as_deref(), Some("sid"));
        assert_eq!(queued(&rig, kept).await, 2);
        assert!(
            click(&rig, kept, &proceed, OWNER, handle)
                .await
                .contains("만료")
        );
        assert_eq!(WOKEN.load(Ordering::SeqCst), 0);
        assert!(refused(kept.get(), "after", Some(rig.api.http.clone())).is_none());

        let (cleared, _) = rig.channel(46, Fault::Clean).await;
        let [clear, _] = card(&rig, cleared).await;
        let reply = click(&rig, cleared, &clear, OWNER, handle).await;
        assert!(reply.contains(SESSION_CLEARED_RESPONSE), "{reply}");
        assert_eq!(rig.stored_selector(cleared).await, None);
        assert_eq!(queued(&rig, cleared).await, 0);
        assert!(
            click(&rig, cleared, &clear, OWNER, handle)
                .await
                .contains("만료")
        );

        let (failed, _) = rig.channel(47, Fault::Publish(2)).await;
        let [clear, _] = card(&rig, failed).await;
        let reply = click(&rig, failed, &clear, OWNER, handle).await;
        assert!(reply.contains("직접 `/clear`"), "{reply}");
        drop(hosting);
        rig.finish().await;
    }

    #[tokio::test]
    async fn two_terminal_refusals_post_one_card_without_native_registration() {
        use crate::services::chat::outbound::answer_port::GatewayPort;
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
            message["content"] == ""
                && message["embeds"][0]["description"]
                    .as_str()
                    .is_some_and(|s| s.contains("안전 검토"))
        }));
        assert_eq!(posts[2]["components"][0]["type"], 17);
    }

    pub async fn only_a_confirmed_slash_clear_forgets_refusals_pg(handle: GatewayEvent) {
        let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
        let hosting = ForcedHosting::non_terminal("claude");
        for (n, fault, forgets) in [(48, Fault::Clean, true), (49, Fault::Publish(2), false)] {
            let (channel, _) = rig.channel(n, fault).await;
            let [_, proceed] = card(&rig, channel).await;
            let replies = rig.clear(Entry::Slash, channel).await;
            assert_eq!(!replies[0].contains(FAILED), forgets, "{replies:?}");
            let reply = click(&rig, channel, &proceed, OWNER, handle).await;
            assert_eq!(reply.contains("만료"), forgets, "{reply}");
            assert!(refused(channel.get(), "after", Some(rig.api.http.clone())).is_none());
        }
        drop(hosting);
        rig.finish().await;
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

async fn invoke_text_stop(rig: &Rig, channel: ChannelId) -> Vec<String> {
    let mut replies = Vec::new();
    let send = |text| {
        replies.push(text);
        std::future::ready(())
    };
    let event = channel.get() + 3;
    super::super::stop::text_stop(&rig.data, channel, OWNER.into(), event, send).await;
    replies
}

#[tokio::test]
async fn text_stop_without_local_turn_reaches_remote_owner_lookup_pg() {
    let rig = Rig::start().await;
    let channel = ChannelId::new(104_571);
    sqlx::query("INSERT INTO sessions (session_key, provider, status, channel_id, instance_id, last_heartbeat) VALUES ('remote-stop-fixture', $1, 'turn_active', $2, 'unavailable-stop-owner', NOW())")
        .bind(rig.data.provider.as_str()).bind(channel.to_string()).execute(&rig.pool).await.unwrap();
    let replies = invoke_text_stop(&rig, channel).await;
    assert_eq!(
        replies,
        ["담당 컴퓨터가 꺼져 있거나 연결되지 않아 중지 요청을 전달하지 못했어요."]
    );
    rig.finish().await;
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

async fn forwarding_peer(rig: &Rig, holder: &str) -> (tokio::net::TcpListener, impl Sized + use<>) {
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
        .bind(holder).bind(serde_json::json!({"agentdesk_api":{"base_url": origin,"cancel_forwarding_v1":true,"session_forwarding":true}}))
        .execute(&rig.pool).await.unwrap();
    (listener, (_live, _seam))
}

#[tokio::test(flavor = "current_thread")]
async fn text_and_slash_clear_reach_the_remote_owner_and_reply_once_pg() {
    use crate::services::cluster::intake_router_hook::owner_record::{self, OwnerIdentity};
    let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
    let holder = "remote-clear-owner";
    let (listener, _peer) = forwarding_peer(&rig, holder).await;
    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel();
    let peer = axum::Router::new().route(
        "/api/channels/{channel}/clear",
        axum::routing::post(
            move |axum::extract::Path(channel): axum::extract::Path<String>,
                  headers: axum::http::HeaderMap,
                  axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(headers["x-agentdesk-session-owner"], holder);
                assert_eq!(body["provider"], "claude");
                assert_eq!(body["discord_actor"], OWNER.to_string());
                seen.send((channel.clone(), body["reason"].clone()))
                    .unwrap();
                axum::Json(
                    serde_json::json!({"channel_id":channel,"provider":"claude","cleared":true,
                "refused":false,"turn_stopped":false,"discarded_count":0,"failed":[],"reason":null,
                "notice":SESSION_CLEARED_RESPONSE,"notice_message_id":null}),
                )
            },
        ),
    );
    let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    for (n, entry) in [(103, Entry::Text), (104, Entry::Slash)] {
        let (channel, _) = rig.channel(n, Fault::Clean).await;
        let id = OwnerIdentity::new("claude", &channel.to_string());
        let mut tx = rig.pool.begin().await.unwrap();
        owner_record::custody::lock(&mut tx, &id).await.unwrap();
        owner_record::acquire_owner_in_tx(&mut tx, &id, holder)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let replies = rig.clear(entry, channel).await;
        assert_eq!(replies, [SESSION_CLEARED_RESPONSE]);
        let command = if entry == Entry::Text {
            "!clear"
        } else {
            "/clear"
        };
        assert_eq!(
            received.try_recv().unwrap(),
            (channel.to_string(), Value::from(command))
        );
        assert!(received.try_recv().is_err());
        assert_eq!(rig.stored_selector(channel).await.as_deref(), Some("sid"));
    }
    server.abort();
    drop(_peer);
    rig.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn text_stop_remote_owner_answers_once_through_forwarding_pg() {
    let rig = Rig::start().await;
    let channel = ChannelId::new(104_591);
    let holder = "remote-text-stop-holder";
    let (listener, _live) = forwarding_peer(&rig, holder).await;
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
                    assert_eq!(
                        body,
                        serde_json::json!({"force": false, "discord_stop": true, "discord_user": OWNER})
                    );
                    seen.fetch_add(1, Ordering::SeqCst);
                    axum::Json(
                        serde_json::json!({"ok": true, "outcome": "herdr", "delivery": "sent"}),
                    )
                }
            },
        ),
    );
    let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    let replies = invoke_text_stop(&rig, channel).await;
    assert_eq!(replies, [crate::services::chat::stop::STOPPING_RESPONSE]);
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
async fn local_active_owner_ignores_configured_remote_but_not_recorded_execution_pg() {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
    let provider = &rig.data.provider;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let configured = "clear-configured-remote";
    let session_remote = "clear-session-remote";
    sqlx::query("INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at) VALUES ($1, 'online', $3, NOW()), ($2, 'online', $3, NOW())")
        .bind(configured).bind(session_remote)
        .bind(serde_json::json!({"intake_worker":{"enabled":true,"providers":["claude"]}}))
        .execute(&rig.pool).await.unwrap();
    for (n, case) in [
        (106, "local"),
        (107, "absent"),
        (108, "execution"),
        (109, "stale"),
        (110, "unavailable"),
        (111, "session"),
    ] {
        let (channel, _) = rig.channel(n, Fault::Clean).await;
        if case != "absent" {
            sqlx::query("INSERT INTO intake_session_owners (provider, raw_channel_id, owner_instance_id, generation) VALUES ($1, $2, $3, 0)")
                .bind(provider.as_str()).bind(channel.to_string()).bind(&local)
                .execute(&rig.pool).await.unwrap();
        }
        match case {
            "stale" => {
                sqlx::query("INSERT INTO intake_session_owners (provider, raw_channel_id, owner_instance_id, generation, status) VALUES ($1, $2, $3, 1, 'released')")
                    .bind(provider.as_str()).bind(channel.to_string()).bind(&local)
                    .execute(&rig.pool).await.unwrap();
            }
            "execution" => {
                hold_execution_on_foreign_node(&rig, channel, HostedState::Bound).await;
            }
            "unavailable" => {
                sqlx::query("UPDATE sessions SET identity_kind='discord_channel', discord_token_hash=$2, channel_id=$3, hosted_execution='{}'::jsonb WHERE session_key=$1")
                    .bind(rig.key(channel).await).bind(&rig.shared().token_hash).bind(channel.to_string())
                    .execute(&rig.pool).await.unwrap();
            }
            "session" => {
                sqlx::query(
                    "UPDATE sessions SET channel_id=$2, instance_id=$3 WHERE session_key=$1",
                )
                .bind(rig.key(channel).await)
                .bind(channel.to_string())
                .bind(session_remote)
                .execute(&rig.pool)
                .await
                .unwrap();
            }
            _ => {}
        }
        let _hosts = crate::config::session_hosts::force_for_test(
            Some(&local),
            &[(channel.get(), configured)],
        );
        let _relation = force_relation_for_test(channel.get(), Relation::NotChild);
        use crate::services::session_host::host_decision::HostDecision;
        let host = crate::services::chat::host_defer_gate::host_decision_of;
        assert!(matches!(
            host(rig.shared(), provider, channel.get()).await,
            HostDecision::Hosted { execution_node, .. } if execution_node == configured
        ));
        let settings = rig.shared().check_settings_owner(provider, channel).await;
        let replies = rig.clear(Entry::Text, channel).await;
        let selector = rig.stored_selector(channel).await;
        if case == "local" {
            assert!(
                settings.is_ok()
                    && replies.len() == 1
                    && replies[0].starts_with(SESSION_CLEARED_RESPONSE)
                    && selector.is_none(),
                "settings: {settings:?}, clear: {replies:?}, selector: {selector:?}"
            );
        } else {
            let foreign = match case {
                "execution" => "held-foreign-owner",
                "unavailable" => "소유 노드를 확인하지 못했어요",
                "session" => session_remote,
                _ => configured,
            };
            assert!(
                settings.unwrap_err().to_string().contains(foreign)
                    && replies.len() == 1
                    && replies[0].contains(foreign)
                    && selector.as_deref() == Some("sid"),
                "clear: {replies:?}, selector: {selector:?}"
            );
            if case == "execution" {
                sqlx::query("UPDATE worker_nodes SET status='offline' WHERE instance_id=$1")
                    .bind(foreign)
                    .execute(&rig.pool)
                    .await
                    .unwrap();
                assert!(
                    rig.shared()
                        .check_settings_owner(provider, channel)
                        .await
                        .unwrap_err()
                        .to_string()
                        .contains(foreign)
                );
            }
        }
    }
    rig.finish().await;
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

#[tokio::test]
async fn clear_does_not_discard_on_durable_owner_query_failure_pg() {
    let rig = Rig::start().await;
    let (channel, _) = rig.channel(104, Fault::Clean).await;
    let mailbox = rig.shared().mailbox(channel);
    let before = mailbox.snapshot().await;
    rig.pool.close().await;
    let replies = rig.clear(Entry::Slash, channel).await;
    assert_eq!(replies.len(), 1);
    assert!(
        replies[0].contains("소유 노드를 확인하지 못했어요"),
        "{replies:?}"
    );
    assert_eq!(
        mailbox
            .snapshot()
            .await
            .v2_queue
            .map_or(0, |(depth, _)| depth),
        before.v2_queue.map_or(0, |(depth, _)| depth)
    );
    assert_eq!(
        rig.shared().core.lock().await.sessions[&channel]
            .session_id
            .as_deref(),
        Some("sid")
    );
    rig.finish().await;
}

async fn fresh_thread(
    parent: u64,
    provider: ProviderKind,
    moved: bool,
) -> (Rig, ChannelId, impl Sized) {
    use crate::services::{agent_protocol::RuntimeHandoffKind, tui_o::cutover::test_override};
    let thread = parent + 1;
    let api = Recorder::start_with(Arc::new(move |_, path| {
        let id = path
            .strip_prefix("/api/v10/channels/")?
            .parse::<u64>()
            .ok()?;
        let child = id == thread;
        Some(serde_json::json!({
            "id": id.to_string(), "guild_id":"1", "name":"fresh", "position":0,
            "permission_overwrites":[], "nsfw":false,
            "type": if child {11} else {0}, "parent_id": child.then(|| parent.to_string()),
            "thread_metadata":{"archived":false,"locked":false,"auto_archive_duration":60,
                "archive_timestamp":"2026-12-29T00:00:00Z"}
        }))
    }))
    .await;
    let mut rig = Rig::start_with_api(api, provider.clone()).await;
    Arc::get_mut(&mut rig.data.shared).unwrap().provider = provider.clone();
    rig.shared().settings.write().await.allowed_channel_ids = vec![parent];
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let kind = if provider == ProviderKind::Claude {
        RuntimeHandoffKind::ClaudeTui
    } else {
        RuntimeHandoffKind::CodexTui
    };
    let home = if moved {
        session_host::thread_host::observe_home(parent, 1, Some(local.clone()));
        "former"
    } else {
        local.as_str()
    };
    let hosts = crate::config::session_hosts::force_for_test(
        Some(&local),
        &[(parent, home), (parent + 2, &local)],
    );
    let boot = test_override::force_channels(&[(parent, kind)]);
    let rest = crate::services::chat::rest_for_test(rig.api.http.clone());
    (rig, thread.into(), (hosts, boot, rest))
}

#[tokio::test]
async fn first_thread_command_clears_on_the_moved_parent_worker_pg() {
    let (rig, thread, _guards) = fresh_thread(7_583_810, ProviderKind::Claude, true).await;
    let registry = crate::services::chat::outbound::registry::new_registry();
    registry
        .register_worker("claude".into(), rig.shared().clone())
        .await;
    let result = registry
        .clear_channel(
            thread,
            Some("claude"),
            "1",
            "!clear".into(),
            Some("!clear"),
            None,
        )
        .await;
    rig.finish().await;
    if let Err(crate::services::chat::status::ChannelClearError::Runtime(why)) = &result {
        panic!("{why}");
    }
    let notice = result.map(|reply| (reply.cleared, reply.notice)).ok();
    assert_eq!(notice, Some((true, SESSION_CLEARED_RESPONSE.into())));
}

#[tokio::test]
async fn first_thread_command_sets_the_next_mode_without_a_window_pg() {
    first_mode(7_583_820, false).await;
    first_mode(7_583_900, true).await;
}

async fn first_mode(parent: u64, moved: bool) {
    use crate::services::chat::runtime_store::channel_prefs::surfaces;
    use session_host::terminal_choice::Mode;
    let (rig, thread, _guards) = fresh_thread(parent, ProviderKind::Codex, moved).await;
    use crate::services::chat::actions::mode_switch::{TuiMode, answer};
    let replies = std::sync::Mutex::new(Vec::new());
    let say = |text| {
        replies.lock().unwrap().push(text);
        std::future::ready(Ok(()))
    };
    let at = (turn_io(&rig.ctx.http), thread, OWNER.into(), "clear-entry");
    let ready = std::future::ready(Ok(()));
    answer(&rig.data, at, 60163003, Some(TuiMode::On), ready, say)
        .await
        .unwrap();
    let calls = replies.into_inner().unwrap();
    let saved = surfaces(&rig.pool).await.unwrap();
    rig.finish().await;
    let next = "다음 글부터 화면 모드로 답해요.";
    assert!(calls.iter().any(|call| call.contains(next)), "{calls:?}");
    assert_eq!(saved[&thread.get()].as_ref().unwrap().mode, Some(Mode::Tui));
}

#[tokio::test]
async fn direct_home_receives_the_first_clear_without_a_thread_owner_pg() {
    use crate::db::channel_home_preferences as homes;
    use crate::services::chat::runtime_store::channel_prefs::{
        change_surface, restore_direct_choices,
    };
    use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
    let (parent, target) = (7_583_850, "direct-worker");
    let (rig, child, _guards) = fresh_thread(parent, ProviderKind::Claude, false).await;
    let id = OwnerIdentity::new("claude", &parent.to_string());
    let saved = homes::write(&rig.pool, &id, 0, uuid::Uuid::new_v4(), Some(target))
        .await
        .unwrap();
    change_surface(&rig.pool, parent, |s| {
        s.mode = Some(session_host::thread_host::Mode::Stream)
    })
    .await
    .unwrap();
    restore_direct_choices(&rig.pool).await.unwrap();
    let homes::WriteOutcome::Applied(home) = saved else {
        panic!("parent did not move")
    };
    session_host::thread_host::observe_home(parent, home.revision, home.home_instance_id);
    assert_forwarded_clear(&rig, &[child], target).await;
    rig.finish().await;
}

#[tokio::test]
async fn direct_first_commands_without_saved_parent_mode_pg() {
    use crate::services::chat::actions::node_choice::{NodeChoice, node_selection_rejection};
    use crate::services::chat::host_defer_gate::host_decision_of;
    use crate::services::chat::queue::input_owner::{ingress, origin::Execution};
    use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override};
    use ProviderKind::{Antigravity, Claude, Codex};
    use serde_json::json;
    use session_host::{host_decision::HostDecision, surface_policy, thread_host};
    let target = "direct-worker";
    let node = NodeChoice {
        instance_id: target.into(),
        hostname: None,
        status: "online".into(),
        offline_reason: None,
        session_api_routable: true,
        direct: true,
    };
    for (parent, provider, moved) in [
        (7_583_940, Claude, false),
        (7_583_950, Codex, false),
        (7_583_960, Antigravity, false),
        (7_583_970, Antigravity, true),
    ] {
        let (rig, child, _guards) = fresh_thread(parent, provider.clone(), false).await;
        let channel = if provider == Antigravity {
            json!(parent.to_string())
        } else {
            json!({"id":parent.to_string(),"runtime":"tui"})
        };
        let home = if moved { "gateway" } else { target };
        let config = serde_json::from_value(json!({
            "server": {},
            "cluster":{"enabled":true,"instance_id":"gateway","gateway_preferred_instance_id":"gateway"},
            "agents":[{"id":"one","name":"One","o_home":home,"channels":{(provider.as_str()):channel}}],
            "agy_acp":{"enabled":true}, "tui_o":{"writer":{"channels":[parent]}}
        })).unwrap();
        let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
        if moved {
            thread_host::observe_home(parent, 1, Some(target.into()));
        }
        assert_forwarded_clear(&rig, &[child, parent.into()], target).await;
        if provider != Antigravity {
            use crate::domain::host_observation::HostKind::HerdrCore;
            thread_host::begin_move(child.get(), HerdrCore, None, Some(thread_host::Mode::Tui));
            thread_host::end_switch(child.get(), true);
        }
        assert_eq!(node_selection_rejection(&node, &provider, parent), None);
        for id in [parent, child.get()] {
            assert_eq!(ingress::execution(&provider, id), Execution::Acp);
            assert_eq!(
                host_decision_of(rig.shared(), &provider, id).await,
                HostDecision::Unconfigured
            );
            assert_eq!(
                surface_policy::mode(&provider, id),
                Ok(thread_host::Mode::Stream)
            );
        }
        rig.finish().await;
    }
}

async fn assert_forwarded_clear(rig: &Rig, channels: &[ChannelId], target: &'static str) {
    let (listener, _peer) = forwarding_peer(rig, target).await;
    let (sent, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let peer = axum::Router::new().route(
        "/api/channels/{channel}/clear",
        axum::routing::post(
            move |axum::extract::Path(channel): axum::extract::Path<String>,
                  headers: axum::http::HeaderMap,
                  axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(headers["x-agentdesk-session-owner"], target);
                sent.send((channel, body["reason"].clone())).unwrap();
                let response = serde_json::json!({"cleared":true,"refused":false,"notice":SESSION_CLEARED_RESPONSE});
                axum::Json(response)
            },
        ),
    );
    let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    for &child in channels {
        let replies = rig.clear(Entry::Text, child).await;
        assert_eq!(
            seen.try_recv().ok(),
            Some((child.to_string(), Value::from("!clear")))
        );
        assert!(seen.try_recv().is_err());
        assert_eq!(replies, [SESSION_CLEARED_RESPONSE]);
    }
    server.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn remote_clear_owner_reads_local_and_foreign_in_one_query_pg() {
    use crate::services::chat::actions::session_owner::remote_clear_owner;
    use crate::services::cluster::intake_router_hook::owner_record::{self, OwnerIdentity};
    let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
    let provider = &rig.data.provider;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let remote = "clear-live-executor";
    sqlx::query("INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at) VALUES ($1, 'online', $2, NOW())")
        .bind(remote)
        .bind(serde_json::json!({"intake_worker":{"enabled":true,"providers":["claude"]}}))
        .execute(&rig.pool).await.unwrap();
    for (n, executor, expected) in [(112, "offline-executor", None), (113, remote, Some(remote))] {
        let (channel, _) = rig.channel(n, Fault::Clean).await;
        if expected.is_none() {
            let id = OwnerIdentity::new(provider.as_str(), &channel.to_string());
            let mut tx = rig.pool.begin().await.unwrap();
            owner_record::custody::lock(&mut tx, &id).await.unwrap();
            owner_record::acquire_owner_in_tx(&mut tx, &id, &local)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        sqlx::query(
            "UPDATE sessions SET channel_id=$2, instance_id=$3, status='idle' WHERE session_key=$1",
        )
        .bind(rig.key(channel).await)
        .bind(channel.to_string())
        .bind(executor)
        .execute(&rig.pool)
        .await
        .unwrap();
        let probe = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with((*rig.pool.connect_options()).clone())
            .await
            .unwrap();
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                probe.clone(),
            ));
        let owner = remote_clear_owner(&shared, &probe, provider, channel)
            .await
            .unwrap();
        assert_eq!(owner.as_deref(), expected);
        let reads: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(generic_plans + custom_plans), 0)::bigint
             FROM pg_prepared_statements WHERE statement NOT LIKE '%pg_prepared_statements%'",
        )
        .fetch_one(&probe)
        .await
        .unwrap();
        probe.close().await;
        assert_eq!(reads, 1, "owner lookup for {executor}");
    }
}

#[tokio::test]
async fn http_clear_clears_all_three_providers_and_cached_sessions_on_parent_and_thread_pg() {
    use crate::db::agents::{channel_ai, finish_switch, has_open_session};
    use crate::db::session_transcripts::{at_clear_request, clear_request_floor};
    use crate::domain::provider::ProviderKind::{Antigravity, Claude, Codex};
    use crate::services::chat::actions::channel_control::{
        ChannelClearBody, Reply, receiver::receive,
    };
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::outbound::{bot_http, registry::new_registry};
    use crate::services::chat::session_runtime::remember_thread_parent_for_tests;
    use crate::services::chat::test_fixtures::serenity_context;

    const PARENT: u64 = 900_000_000_125_519_100;
    const THREAD: u64 = PARENT + 1;
    const SINGLE_PARENT: u64 = 900_000_000_125_519_200;
    const MEM_ONLY_PARENT: u64 = 900_000_000_125_519_300;

    let mut config = crate::config::Config::default();
    for parent in [PARENT, SINGLE_PARENT, MEM_ONLY_PARENT] {
        let agent = format!(
            "{{id: a{parent}, name: SwitchClear, provider: claude, channels: {{claude: {{id: '{parent}'}}}}}}"
        );
        config.agents.push(serde_yaml::from_str(&agent).unwrap());
        config.discord.channel_ai_switch.push(format!("a{parent}"));
    }
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _live = crate::config_live_reload::test_live_guard(lock);
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &root.path().join("config/agentdesk.yaml"),
    );
    crate::config_live_reload::install(config.clone());
    let (db, pool) = postgres().await;
    crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
        .await
        .unwrap();
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let _hosts = crate::config::session_hosts::force_for_test(
        Some(&local),
        &[
            (PARENT, &local),
            (THREAD, &local),
            (SINGLE_PARENT, &local),
            (MEM_ONLY_PARENT, &local),
        ],
    );
    let mock = discord_mock::DiscordMockState::new();
    for parent in [PARENT, SINGLE_PARENT, MEM_ONLY_PARENT] {
        mock.allow_guild_channel(parent, "switch-clear");
    }
    mock.add_thread(THREAD, PARENT);
    let (proxy, gateway, server) = discord_mock::start(mock).await;
    remember_thread_parent_for_tests(ChannelId::new(THREAD), ChannelId::new(PARENT));

    let registry = Arc::new(new_registry());
    let mut workers = std::collections::HashMap::new();
    for provider in [Claude, Codex, Antigravity] {
        let mut worker = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let data = Arc::get_mut(&mut worker).unwrap();
        data.provider = provider.clone();
        data.settings.get_mut().provider = provider.clone();
        data.settings.get_mut().allowed_channel_ids = vec![PARENT, SINGLE_PARENT, MEM_ONLY_PARENT];
        data.health_registry = Arc::downgrade(&registry);
        data.set_token_hash_for_test(&format!("http-clear-{}", provider.as_str()));
        data.http
            .cached_bot_token
            .set(format!("token-{}", provider.as_str()))
            .unwrap();
        let ctx = serenity_context(proxy.clone(), gateway.clone()).await;
        assert!(worker.http.gateway.set(bot_http::connection(ctx)).is_ok());
        registry
            .register(provider.as_str().into(), worker.clone())
            .await;
        workers.insert(provider, worker);
    }

    channel_ai(&pool, PARENT, PARENT, &Claude, None)
        .await
        .unwrap();
    channel_ai(&pool, PARENT, PARENT, &Claude, Some(&Codex))
        .await
        .unwrap();
    finish_switch(&pool, PARENT, &Claude, &Codex).await.unwrap();
    channel_ai(&pool, THREAD, PARENT, &Codex, None)
        .await
        .unwrap();
    channel_ai(&pool, SINGLE_PARENT, SINGLE_PARENT, &Claude, None)
        .await
        .unwrap();
    channel_ai(&pool, MEM_ONLY_PARENT, MEM_ONLY_PARENT, &Claude, None)
        .await
        .unwrap();

    for (ch, parent, with_db) in [
        (PARENT, PARENT, true),
        (THREAD, PARENT, true),
        (SINGLE_PARENT, SINGLE_PARENT, true),
        (MEM_ONLY_PARENT, MEM_ONLY_PARENT, false),
    ] {
        let channel = ChannelId::new(ch);
        for provider in [Claude, Codex, Antigravity] {
            let worker = &workers[&provider];
            map_channel(worker, channel, &format!("ch-{ch}")).await;
            let sid = format!("{}-cached-{ch}", provider.as_str());
            {
                let mut core = worker.core.lock().await;
                let entry = core.sessions.get_mut(&channel).unwrap();
                entry.session_id = Some(sid.clone());
                entry.cleared = false;
            }
            if with_db {
                let key = crate::services::chat::adk_session::build_adk_session_key(
                    worker, channel, &provider, None,
                )
                .await
                .unwrap();
                let thread_col = (ch != parent).then(|| ch.to_string());
                sqlx::query(
                    "INSERT INTO sessions (session_key, provider, discord_token_hash, channel_id, thread_channel_id, identity_kind, status, claude_session_id, raw_provider_session_id)
                     VALUES ($1, $2, $3, $4, $5, 'discord_channel', 'idle', $6, $6)",
                )
                .bind(key)
                .bind(provider.as_str())
                .bind(&worker.token_hash)
                .bind(ch.to_string())
                .bind(thread_col)
                .bind(&sid)
                .execute(&pool)
                .await
                .unwrap();
            }
        }
    }

    let single_body = ChannelClearBody {
        reason: "single provider clear".into(),
        cancel: None,
        provider: Some("codex".into()),
        idle_family: None,
        discord_actor: None,
    };
    let Reply(status, payload, _) = at_clear_request(
        clear_request_floor(),
        receive(
            &registry,
            ChannelId::new(SINGLE_PARENT),
            &single_body,
            "api:test",
            None,
            Some(&local),
            None,
        ),
    )
    .await;
    assert_eq!(status, 200, "{payload}");
    assert_eq!(payload["cleared"], true, "{payload}");
    assert!(
        workers[&Codex]
            .core
            .lock()
            .await
            .sessions
            .get(&ChannelId::new(SINGLE_PARENT))
            .and_then(|s| s.session_id.as_ref())
            .is_none()
    );
    assert!(
        workers[&Claude]
            .core
            .lock()
            .await
            .sessions
            .get(&ChannelId::new(SINGLE_PARENT))
            .and_then(|s| s.session_id.as_ref())
            .is_some(),
        "explicit single-provider HTTP clear must not clear other providers"
    );

    let all_body = ChannelClearBody {
        reason: "http clear all".into(),
        cancel: None,
        provider: None,
        idle_family: None,
        discord_actor: None,
    };
    for (ch, check_db) in [(PARENT, true), (THREAD, true), (MEM_ONLY_PARENT, false)] {
        let channel = ChannelId::new(ch);
        let Reply(status, payload, _) = at_clear_request(
            clear_request_floor(),
            receive(
                &registry,
                channel,
                &all_body,
                "api:test",
                None,
                Some(&local),
                None,
            ),
        )
        .await;
        assert_eq!(status, 200, "ch={ch} payload={payload}");
        assert_eq!(payload["cleared"], true, "ch={ch} payload={payload}");
        for provider in [Claude, Codex, Antigravity] {
            let cached = workers[&provider]
                .core
                .lock()
                .await
                .sessions
                .get(&channel)
                .and_then(|s| s.session_id.clone());
            assert!(
                cached.is_none(),
                "ch={ch} provider={} still has cached session {:?}",
                provider.as_str(),
                cached
            );
            if check_db {
                assert!(
                    !has_open_session(&pool, ch, provider.as_str())
                        .await
                        .unwrap(),
                    "ch={ch} provider={} still has open DB session",
                    provider.as_str()
                );
            }
        }
    }

    server.abort();
    pool.close().await;
    db.drop().await;
}
