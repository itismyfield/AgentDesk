//! A headless routine run through the real headless start on its agent's primary channel: the
//! channel's session, clear boundary and session row stay as they were from start to turn end.
use crate::services::discord::admin_host_guard::tests::{ModeTmux, Recorder, Tmux, api_child};
use crate::services::discord::health::routine_ports::build_routine_agent_executor;
use crate::services::discord::health::{
    HealthRegistry, reserve_headless_agent_turn,
    start_reserved_headless_agent_turn_with_owner_channel,
};
use crate::services::discord::host_defer_gate::tests::{map_channel, postgres};
use crate::services::discord::host_teardown_gate::test_support::channel_key;
use crate::services::discord::inflight::load_inflight_state_read_only;
use crate::services::discord::router::message_handler::headless_turn::STARTS_RESOLVED;
use crate::services::discord::{SharedData, host_teardown_fixture_test_host};
use crate::services::provider::ProviderKind;
use crate::services::routines::agent_executor::RoutineAgentExecutor;
use crate::services::routines::execution_mode::{
    ExecutionDefinition, RoutineExecutionMode, RunnerSpec,
};
use crate::services::routines::store::{ClaimedRoutineRun, NewRoutine, RoutineStore};
use crate::test_support::wait::{WAIT_CAP, await_within};
use crate::ui::ai_screen::{HistoryItem, HistoryType};
use poise::serenity_prelude::ChannelId;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

const PRIMARY: ChannelId = ChannelId::new(1_479_671_302_387_081_171);
const THREAD: ChannelId = ChannelId::new(1_479_671_302_387_081_172);
const LABEL: &str = "routine-process 9100 nightly agent8117";
const TEST: &str =
    "services::discord::router::message_handler::headless_turn::isolated_context::tests::";
struct Fixture {
    /// Directory of the stub CLIs and their `release` file.
    stubs: std::path::PathBuf,
    /// Records every runtime API call, the session status hook among them.
    api: Recorder,
    discord: crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock::DiscordMockState,
    db: crate::db::test_postgres_db::TestPostgresDb,
    pool: PgPool,
    shared: Arc<SharedData>,
    registry: Arc<HealthRegistry>,
    _workdir: tempfile::TempDir,
    // Environment guards restore in this order; the root guard holds the lock and goes last.
    _clis: [crate::config::TestEnvVarGuard; 2],
    _config: crate::config::TestEnvVarGuard,
    _tmux: ModeTmux,
    _root: crate::config::TestRuntimeRootGuard,
}

/// The provider CLI is pinned to a stub that holds its turn open until `release`, or until its
/// directory goes away with a failed test; it then answers with the `answer` file or fails.
async fn fixture() -> Fixture {
    fixture_for(ProviderKind::Claude, false).await
}

async fn fixture_for(provider: ProviderKind, boot_process_generation: bool) -> Fixture {
    let root = crate::config::TestRuntimeRootGuard::new();
    // A config override in the environment would hide the agent written under this root.
    let unset = crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock;
    let config_override = unset("AGENTDESK_CONFIG");
    let workdir = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config::default();
    config.agents.push(
        serde_yaml::from_str(&format!(
            "id: agent8117\nname: Test\nchannels:\n  {}:\n    id: '{}'\n    workspace: {}\n",
            provider.as_str(),
            PRIMARY.get(),
            workdir.path().display()
        ))
        .unwrap(),
    );
    let path = crate::runtime_layout::config_file_path(root.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_yaml::to_string(&config).unwrap()).unwrap();
    let tmux = ModeTmux::install();
    tmux.serve(Tmux::Live);
    let paths = std::env::var_os("PATH").unwrap();
    let stubs = std::env::split_paths(&paths).next().unwrap();
    let hold = concat!(
        "#!/bin/sh\nd=\"$(dirname \"$0\")\"\n",
        "case \"$*\" in *--version*) echo 0.0.0-stub; exit 0 ;; esac\n",
        "echo run >> \"$d/spawned\"\n",
        "while [ -d \"$d\" ] && [ ! -e \"$d/release\" ]; do sleep 0.05; done\n",
        "[ -e \"$d/answer\" ] || exit 1\n",
        "case \"${0##*/}\" in codex)\n",
        "printf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"81170000-0000-4000-8000-000000000001\"}'\n",
        "printf '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"%s\"}}\\n' \"$(cat \"$d/answer\")\"\n",
        "printf '%s\\n' '{\"type\":\"turn.completed\",\"usage\":{}}'; exit 0 ;; esac\n",
        "printf '{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"%s\",",
        "\"session_id\":\"81170000-0000-4000-8000-000000000001\"}\\n' \"$(cat \"$d/answer\")\"\n"
    );
    for cli in ["claude", "codex"] {
        std::fs::write(stubs.join(cli), hold).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(stubs.join(cli), mode).unwrap();
    }
    // The override skips binary discovery, so no installed CLI can be picked over the stub.
    let pin = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let clis = [
        pin("AGENTDESK_CLAUDE_PATH", &stubs.join("claude")),
        pin("AGENTDESK_CODEX_PATH", &stubs.join("codex")),
    ];
    let api = Recorder::start().await;
    crate::services::discord::internal_api::init(api.port, None);
    let (db, pool) = postgres().await;
    // A real token hash shape, so the runtime API accepts the identity a session hook names.
    let mut shared = host_teardown_fixture_test_host::shared_on(&pool).await;
    let writable = Arc::get_mut(&mut shared).unwrap();
    if boot_process_generation {
        use crate::services::discord::runtime_store;

        let _publication = runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let generation = runtime_store::load_generation();
        assert_ne!(generation, 0, "fixture process generation");
        writable.restart.current_generation = generation;
    }
    writable.token_hash = "discord_8117811781178117".to_string();
    writable.provider = provider.clone();
    shared.settings.write().await.provider = provider.clone();
    let registry = Arc::new(HealthRegistry::new());
    registry
        .register(provider.as_str().to_string(), shared.clone())
        .await;
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    let discord = discord_mock::DiscordMockState::new();
    for channel in [PRIMARY, THREAD] {
        discord.name_channel(channel.get(), "discord-named");
    }
    let (proxy, gateway, _server) = discord_mock::start(discord.clone()).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    registry
        .register_http(provider.as_str().to_string(), ctx.http.clone())
        .await;
    shared.http.cached_serenity_ctx.set(ctx).unwrap();
    let token = "test-token".to_string();
    shared.http.cached_bot_token.set(token).unwrap();
    for (channel, name) in [(PRIMARY, "primary-agent"), (THREAD, "thread-agent")] {
        map_channel(&shared, channel, name).await;
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.current_path = Some(workdir.path().display().to_string());
        session.session_id = Some("primary-sid".into());
        session.cleared = true;
        session.history.push(HistoryItem {
            item_type: HistoryType::User,
            content: "primary talk".into(),
        });
        drop(core);
        let tmux_name = provider.build_tmux_session_name(name);
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind,
                                   discord_token_hash, channel_id, claude_session_id)
             VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, 'primary-sid')",
        )
        .bind(channel_key(&shared, &tmux_name))
        .bind(provider.as_str())
        .bind(&shared.token_hash)
        .bind(channel.get().to_string())
        .execute(&pool)
        .await
        .unwrap();
    }
    Fixture {
        stubs,
        api,
        discord,
        db,
        pool,
        shared,
        registry,
        _workdir: workdir,
        _clis: clis,
        _config: config_override,
        _tmux: tmux,
        _root: root,
    }
}

fn routine(mode: Option<Value>) -> Value {
    let mut metadata = json!({"routine_id":"routine-8117","routine_run_id":"run-8117",
        "agent_id":"agent8117","execution_strategy":"fresh","execution_mode":"process",
        "is_dm":false});
    if let Some(mode) = mode {
        metadata["routine_run_mode"] = mode;
    }
    metadata
}

async fn start(
    fixture: &Fixture,
    channel: ChannelId,
    hint: &str,
    metadata: Value,
    label: Option<&str>,
) -> Result<(), String> {
    let started = start_turn(fixture, channel, hint, metadata, label).await;
    started.map(drop)
}

/// The started turn's id.
async fn start_turn(
    fixture: &Fixture,
    channel: ChannelId,
    hint: &str,
    metadata: Value,
    label: Option<&str>,
) -> Result<String, String> {
    start_reserved_headless_agent_turn_with_owner_channel(
        &fixture.registry,
        channel,
        channel,
        ProviderKind::Claude,
        "nightly report".to_string(),
        Some("routine".into()),
        Some(metadata),
        Some(hint.to_string()),
        label.map(str::to_owned),
        reserve_headless_agent_turn(channel),
    )
    .await
    .map(|started| started.turn_id)
    .map_err(|error| format!("{error:?}"))
}

/// Serves the real runtime API on the fixture's database, so session hooks write real rows.
async fn real_api(fixture: &Fixture) -> tokio::task::AbortHandle {
    let config = crate::config::Config::default();
    let engine = crate::ke_engine_test_host::policy_engine(&config).unwrap();
    let broadcast = crate::eventbus::new_broadcast();
    let buffer = crate::eventbus::spawn_batch_flusher(broadcast.clone());
    let app = crate::server::routes::api_router_with_pg(
        engine,
        config,
        broadcast,
        buffer,
        Some(fixture.registry.clone()),
        Some(fixture.pool.clone()),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    crate::services::discord::internal_api::init(port, Some(fixture.pool.clone()));
    let serving = axum::Router::new().nest("/api", app);
    let serving = serving.into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, serving).await.unwrap() }).abort_handle()
}

/// Everything of the channel a later turn of its own would read back.
async fn channel_state(fixture: &Fixture, channel: ChannelId) -> String {
    let session = {
        let core = fixture.shared.core.lock().await;
        let session = &core.sessions[&channel];
        let history: Vec<_> = session.history.iter().map(|item| &item.content).collect();
        format!(
            "{:?}",
            (
                &session.session_id,
                session.memento_context_loaded,
                &history,
                session.pending_uploads.len(),
                session.cleared,
                &session.channel_name,
                &session.current_path,
                session.worktree.is_some(),
            )
        )
    };
    let id = channel.get().to_string();
    let boundaries: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM channel_session_clear_boundaries WHERE channel_id = $1",
    )
    .bind(&id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT session_key, agent_id, claude_session_id FROM sessions
         WHERE channel_id = $1 AND identity_kind = 'discord_channel' ORDER BY id",
    )
    .bind(&id)
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    format!("{session} boundaries={boundaries} rows={rows:?}")
}

async fn turn_active(fixture: &Fixture, channel: ChannelId) -> bool {
    let mailbox = crate::services::discord::mailbox_snapshot(&fixture.shared, channel).await;
    mailbox.cancel_token.is_some()
}

/// Releases the stub CLI and waits for the turn to release the mailbox and finish finalizing.
async fn turn_ended(fixture: &Fixture, channel: ChannelId) {
    std::fs::write(fixture.stubs.join("release"), "").unwrap();
    let finalizing = &fixture.shared.restart.finalizing_turns;
    let ended = async {
        while turn_active(fixture, channel).await
            || finalizing.load(std::sync::atomic::Ordering::Relaxed) > 0
        {
            tokio::task::yield_now().await;
        }
    };
    await_within(ended, WAIT_CAP).await;
    std::fs::remove_file(fixture.stubs.join("release")).unwrap();
}

/// What the runtime API was sent about sessions: the keys of every status, the identity kinds
/// they named, the keys reported ended, and how many session rows were deleted.
fn status_posts(fixture: &Fixture) -> (Vec<String>, Vec<String>, Vec<String>, usize) {
    let (mut keys, mut kinds, mut ended, mut deleted) = (Vec::new(), Vec::new(), Vec::new(), 0);
    for call in fixture.api.take() {
        deleted += usize::from(call.starts_with("DELETE /api/dispatched-sessions/webhook"));
        let Some(body) = call.strip_prefix("POST /api/dispatched-sessions/webhook ") else {
            continue;
        };
        let body: Value = serde_json::from_str(body).unwrap();
        let key = body["session_key"].as_str().unwrap().to_string();
        if body["status"] == "disconnected" {
            ended.push(key.clone());
        }
        keys.push(key);
        kinds.extend(body["identity_kind"].as_str().map(str::to_owned));
    }
    keys.sort();
    keys.dedup();
    kinds.sort();
    kinds.dedup();
    (keys, kinds, ended, deleted)
}

#[tokio::test]
async fn a_headless_run_leaves_its_primary_channel_session_untouched_pg() {
    if !api_child(&format!(
        "{TEST}a_headless_run_leaves_its_primary_channel_session_untouched_pg"
    )) {
        return;
    }
    let fixture = fixture().await;
    let headless = || routine(Some(json!("headless")));
    // A primary channel without a live session gets none from the run, at start or at its end.
    let live = fixture.shared.core.lock().await.sessions.remove(&PRIMARY);
    let earlier = Some("routine-process 9000 nightly agent8117");
    assert_eq!(
        start(&fixture, PRIMARY, "primary-agent", headless(), earlier).await,
        Ok(())
    );
    let sessionless = || async {
        !fixture
            .shared
            .core
            .lock()
            .await
            .sessions
            .contains_key(&PRIMARY)
    };
    assert!(sessionless().await, "at start");
    turn_ended(&fixture, PRIMARY).await;
    assert!(sessionless().await, "at end");
    // The failed turn keeps its row for a delivery retry; the next run starts from none.
    assert!(crate::services::discord::inflight::clear_inflight_state(
        &ProviderKind::Claude,
        PRIMARY.get()
    ));
    fixture
        .shared
        .core
        .lock()
        .await
        .sessions
        .insert(PRIMARY, live.unwrap());
    fixture.api.take();

    let before = channel_state(&fixture, PRIMARY).await;
    assert_eq!(
        start(&fixture, PRIMARY, "primary-agent", headless(), Some(LABEL)).await,
        Ok(())
    );
    // The run is pinned isolated under its own key and started cold.
    let row = load_inflight_state_read_only(&ProviderKind::Claude, PRIMARY.get()).unwrap();
    let per_run = channel_key(
        &fixture.shared,
        &ProviderKind::Claude.build_tmux_session_name(LABEL),
    );
    assert!(row.routine_presentation.isolated_run() && turn_active(&fixture, PRIMARY).await);
    assert_eq!(row.session_key.as_deref(), Some(per_run.as_str()));
    assert_eq!(row.session_id, None);
    let starts = STARTS_RESOLVED.lock().unwrap().clone();
    let resolved = starts.iter().rev().find(|(at, _)| *at == PRIMARY.get());
    let resolved = resolved.unwrap().1.clone();
    assert!(
        resolved.contains(&per_run) && resolved.ends_with("None"),
        "{resolved}"
    );
    assert_eq!(channel_state(&fixture, PRIMARY).await, before, "at start");
    turn_ended(&fixture, PRIMARY).await;
    assert_eq!(channel_state(&fixture, PRIMARY).await, before, "at end");
    // Session status went only to the per-run key, never as the channel's own identity, and
    // the finished run's own row was reported ended and removed.
    let snapshot = vec!["scheduled_snapshot".to_string()];
    assert_eq!(
        status_posts(&fixture),
        (vec![per_run.clone()], snapshot, vec![per_run], 1)
    );

    // Positive control: the same routine as a shared-session fresh run does clear its channel.
    let shared_before = channel_state(&fixture, THREAD).await;
    let label = "routine-process 9200 nightly agent8117";
    assert_eq!(
        start(&fixture, THREAD, "thread-agent", routine(None), Some(label)).await,
        Ok(())
    );
    let shared_after = channel_state(&fixture, THREAD).await;
    assert!(
        shared_before.starts_with("(Some(\"primary-sid\"),")
            && shared_before.contains("boundaries=0")
            && shared_after.starts_with("(None,")
            && shared_after.contains("boundaries=1"),
        "{shared_before} -> {shared_after}"
    );
    let shared_key = channel_key(
        &fixture.shared,
        &ProviderKind::Claude.build_tmux_session_name(label),
    );
    turn_ended(&fixture, THREAD).await;
    // A turn that shares its channel's session never ends or removes that session's row.
    let channel = vec!["discord_channel".to_string()];
    assert_eq!(
        status_posts(&fixture),
        (vec![shared_key], channel, Vec::new(), 0)
    );
    fixture.db.drop().await;
}

type Claim = (
    RoutineStore,
    RoutineAgentExecutor,
    ClaimedRoutineRun,
    String,
);

/// A fresh routine claimed for the real launcher: headless, or null-mode with its saved thread.
async fn routine_claim(
    fixture: &Fixture,
    headless: bool,
    thread: Option<ChannelId>,
    retries: i32,
) -> Claim {
    routine_claim_with(fixture, headless, thread, (retries, None)).await
}

/// The same claim with its failure policy: `(max retries, fallback agent)`.
async fn routine_claim_with(
    fixture: &Fixture,
    headless: bool,
    thread: Option<ChannelId>,
    (retries, fallback): (i32, Option<&str>),
) -> Claim {
    let (store, attached) = attach_routine(fixture, headless, thread, (retries, fallback)).await;
    let routine_id = attached.id;
    let claimed = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    assert_eq!(claimed.routine_id, routine_id);
    let registry = Some(fixture.registry.clone());
    let executor = build_routine_agent_executor(Arc::new(fixture.pool.clone()), registry, 60)
        .with_headless_fresh_agents(true);
    (store, executor, claimed, routine_id)
}

async fn attach_routine(
    fixture: &Fixture,
    headless: bool,
    thread: Option<ChannelId>,
    (retries, fallback): (i32, Option<&str>),
) -> (
    RoutineStore,
    crate::services::routines::store::RoutineRecord,
) {
    let pool = &fixture.pool;
    // Only the routine attached here is due, so the claim below is its run.
    sqlx::query("UPDATE routines SET status = 'paused'")
        .execute(pool)
        .await
        .unwrap();
    for agent in ["agent8117"].into_iter().chain(fallback) {
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_cc, discord_channel_cdx)
             VALUES ($1, 'A', $2,
                     CASE WHEN $2 = 'claude' THEN $3 END,
                     CASE WHEN $2 = 'codex' THEN $3 END)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(agent)
        .bind(fixture.shared.provider.as_str())
        .bind(PRIMARY.get().to_string())
        .execute(pool)
        .await
        .unwrap();
    }
    let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
        Arc::new(pool.clone()),
        "Asia/Seoul",
        256 * 1024,
    );
    let routine_row = NewRoutine {
        agent_id: Some("agent8117".into()),
        fallback_agent_id: fallback.map(str::to_string),
        max_retries: Some(retries),
        script_ref: Some("nightly.js".into()),
        name: "nightly".into(),
        status: None,
        execution_strategy: "fresh".into(),
        schedule: None,
        next_due_at: Some(chrono::Utc::now() - chrono::Duration::minutes(1)),
        checkpoint: None,
        discord_thread_id: thread.map(|thread| thread.get().to_string()),
        timeout_secs: None,
    };
    let definition = ExecutionDefinition {
        mode: RoutineExecutionMode::Headless,
        runner: RunnerSpec::quickjs(&"nightly.js"),
    };
    let definition = headless.then_some(&definition);
    let attached = store
        .attach_routine_with_execution(routine_row, definition, 3)
        .await
        .unwrap();
    (store, attached)
}

/// `(status, retry_count, result status)` of a run.
async fn run_state(fixture: &Fixture, run: &str) -> (String, i32, Option<String>) {
    sqlx::query_as(
        "SELECT status, retry_count, result_json ->> 'status' FROM routine_runs WHERE id = $1",
    )
    .bind(run)
    .fetch_one(&fixture.pool)
    .await
    .unwrap()
}

/// The channel's session rows, whole.
async fn session_rows(fixture: &Fixture, channel: ChannelId) -> Vec<String> {
    sqlx::query_scalar("SELECT to_jsonb(s)::text FROM sessions s WHERE channel_id = $1 ORDER BY id")
        .bind(channel.get().to_string())
        .fetch_all(&fixture.pool)
        .await
        .unwrap()
}

fn nothing_ran(fixture: &Fixture, channels: &[ChannelId]) -> bool {
    let idle = |channel: &ChannelId| {
        load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).is_none()
    };
    !fixture.stubs.join("spawned").exists() && channels.iter().all(idle)
}

#[tokio::test]
async fn process_expires_after_start_reservation_pg() {
    use crate::services::routines::{
        CHECK_NOW, RoutineScriptLoader, agent_executor::owner_hook_tests::OWNER,
        execute_claimed_script_run,
    };
    if !api_child(&format!("{TEST}process_expires_after_start_reservation_pg")) {
        return;
    }
    let fixture = fixture().await;
    let (store, executor, claimed, _) = routine_claim(&fixture, true, None, 1).await;
    let id = claimed.run_id.clone();
    let root = fixture._workdir.path();
    let path = root.join("nightly.js");
    let expiry = "2099-01-01T00:00:00Z";
    std::fs::write(
        &path,
        format!(
            r#"agentdesk.routines.register({{
        name: "nightly", metadata: {{once: true, expiresAt: "{expiry}"}},
        tick() {{ return {{action: "agent", prompt: "nightly report"}}; }}
    }});"#
        ),
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(root, &path).unwrap();
    let dirs = [root.to_path_buf()];
    let core = fixture.shared.core.lock().await;
    let mut start = std::pin::pin!(OWNER.scope(
        fixture.shared.mailbox(PRIMARY),
        execute_claimed_script_run(
            &store,
            &loader,
            &dirs,
            Some(&executor),
            claimed,
            false,
            None
        )
    ));
    let reserved = crate::test_support::wait::poll_within(
        async || {
            let status = run_state(&fixture, &id).await.2;
            (status.as_deref() == Some("start_pending"))
                .then_some(())
                .ok_or_else(|| format!("{status:?}"))
        },
        WAIT_CAP,
        "process reservation",
    );
    tokio::select! {
        result = &mut start => panic!("ended before reservation: {result:?}"),
        result = reserved => result.unwrap(),
    }
    drop(core);
    let outcome = CHECK_NOW
        .scope(expiry.parse().unwrap(), start)
        .await
        .unwrap()
        .unwrap();
    turn_ended(&fixture, PRIMARY).await;
    assert!(nothing_ran(&fixture, &[PRIMARY]), "{outcome:?}");
    assert_eq!(
        run_state(&fixture, &id).await,
        ("failed".into(), 0, Some("expired".into()))
    );
    fixture.db.drop().await;
}

#[path = "isolated_context_thread_tests.rs"]
mod thread_tests;
#[path = "unverified_thread_tests.rs"]
mod unverified_thread_tests;
