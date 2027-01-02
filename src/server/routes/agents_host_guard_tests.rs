use crate::server::routes::api_transport_tests::pg_route_state;
use crate::services::session_host;
use crate::services::tui_o::turn_mode::TestConfirmation;
use adk_chat::services::chat::watch::supervisor::{
    Supervisor,
    tests::{BUSY, Fake, IDLE, tick_settled},
};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;

use crate::services::chat::host_defer_gate::tests::{Case, postgres};
use crate::services::chat::host_teardown_gate::test_support::Stored;

async fn seed_turn(
    pool: &sqlx::PgPool,
    case: Case,
    (agent, name): (&str, &str),
    host: &str,
    channel: u64,
) -> i64 {
    let key = format!("claude/p4c2/{host}:{name}");
    case.seed(pool, &key, name, channel).await;
    sqlx::query("INSERT INTO agents (id, name, provider) VALUES ($1, $1, 'claude')")
        .bind(agent)
        .execute(pool)
        .await
        .expect("seed agent");
    sqlx::query(
        "UPDATE sessions SET agent_id = $2, thread_channel_id = $3, status = 'turn_active',
                last_heartbeat = NOW(), instance_id = NULL
          WHERE session_key = $1 RETURNING id",
    )
    .bind(&key)
    .bind(agent)
    .bind(channel.to_string())
    .fetch_one(pool)
    .await
    .map(|row| sqlx::Row::get(&row, "id"))
    .expect("working session row")
}

async fn row_status(pool: &sqlx::PgPool, id: i64) -> String {
    let status = sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1").bind(id);
    status.fetch_one(pool).await.expect("session status")
}

#[tokio::test]
async fn auth_login_routes_refuse_a_target_another_host_claims() {
    use super::super::provider_auth_profiles::{LoginStartBody, login_start, remove_profile};
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let scratch_home = tempfile::tempdir().expect("scratch home");
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _home = set("HOME", scratch_home.path());
    let provider = crate::domain::provider::ProviderKind::Claude;
    let profile = "p4c2-hosted-login";
    let session =
        crate::services::provider_auth_profile::login_tmux_session_name(&provider, profile);
    let marker = session_host::session_temp_path(&session, "host_kind");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(&marker, "herdr_core").unwrap();
    let home = crate::services::provider_auth_profile::extra_account_home(&provider, profile);

    let body = Some(Json(LoginStartBody {
        profile_id: Some(profile.to_string()),
    }));
    let started = login_start(Path("claude".to_string()), body).await;
    let error = started.expect_err("the login start is refused");
    assert_eq!(error.status(), StatusCode::CONFLICT, "{error:?}");
    assert!(
        !home.expect("profile home").exists(),
        "no profile home is created"
    );

    let removed = remove_profile(Path(("claude".to_string(), profile.to_string()))).await;
    let error = removed.expect_err("the unlink is refused");
    assert_eq!(error.status(), StatusCode::CONFLICT, "{error:?}");

    std::fs::remove_file(&marker).unwrap();
    let removed = remove_profile(Path(("claude".to_string(), profile.to_string()))).await;
    let error = removed.expect_err("main's unlink finds no such profile");
    assert_ne!(error.status(), StatusCode::CONFLICT, "{error:?}");
}

#[tokio::test]
async fn stop_routes_keep_a_runtime_turn_on_another_host_pg() {
    use crate::services::chat::host_teardown_fixture_test_host::runtime;
    use crate::services::chat::host_teardown_gate::test_support::nameless_turn;
    let (db, pool) = postgres().await;
    let (shared, registry) = runtime(&pool).await;
    let mut state = pg_route_state(pool.clone(), None);
    state.health_registry = Some(registry.clone());
    let provider = crate::domain::provider::ProviderKind::Claude;
    let remote = "p6asb-remote";
    for (n, other_host) in [true, false].into_iter().enumerate() {
        let (agent, name) = (
            format!("p6asb-agent-{n}"),
            provider.build_tmux_session_name(&format!("p6asb-stop-{n}")),
        );
        let channel = 1_479_671_302_923_000_000 + n as u64;
        let legacy = Case::Stored(Stored::Legacy);
        let id = seed_turn(&pool, legacy, (&agent, &name), remote, channel).await;
        sqlx::query("UPDATE sessions SET provider = 'claude' WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .expect("set provider");
        let channel_id = crate::domain::ids::ChannelId::new(channel);
        let token = nameless_turn(&shared, channel_id).await;
        if other_host {
            let moved = format!("{name}-moved");
            let marker = session_host::session_temp_path(&moved, "host_kind");
            std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(&marker, "herdr_core").unwrap();
            token.bind_claude_tmux_session(&moved);
        }

        let (status, Json(stop)) = super::stop_agent_turn(
            State(state.clone()),
            Path(agent.clone()),
            None,
            axum::body::Bytes::new(),
        )
        .await;
        let what = format!("other_host={other_host}");
        let cancelled = || token.cancelled.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(status, StatusCode::CONFLICT, "{what}: {stop}");
        assert_eq!(row_status(&pool, id).await, "turn_active", "{what}");
        assert!(!cancelled(), "{what}: an unverified turn keeps the actor");
    }
    db.drop().await;
}

const THREAD_ID: &str = "1489000000000000001";

#[tokio::test(flavor = "current_thread")]
async fn thread_session_hook_lists_under_parent_session_agent_pg() {
    let (pg_db, pool) = postgres().await;
    let agent = "thread-parent-agent";
    let (long_parent, korean_parent) = ("1489000000000000002", "1489000000000000003");
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        agent,
        Some(long_parent),
        Some(korean_parent),
    )
    .await;
    let host = crate::services::platform::hostname_short();
    let claude = crate::domain::provider::ProviderKind::Claude;
    let cases = [
        ("adk-cc", None, THREAD_ID, false),
        (
            "abcdefghijklmnopqrstuvwxyz-cc",
            Some(long_parent),
            "1489000000000000011",
            true,
        ),
        (
            "에이전트데스크-작업채널",
            Some(korean_parent),
            "1489000000000000021",
            false,
        ),
    ];
    let mut thread_keys = Vec::new();
    for (parent_name, parent_channel, thread_id, seed_agentless_thread) in cases {
        let namespace = format!("claude/discord_0123456789abcdef/{host}");
        let parent_key = format!(
            "{namespace}:{}",
            claude.build_tmux_session_name(parent_name)
        );
        let thread_name = claude.build_tmux_session_name(&format!("{parent_name}-t{thread_id}"));
        let thread_key = format!("{namespace}:{thread_name}");
        let insert =
            "INSERT INTO sessions (session_key, agent_id, provider, status, last_heartbeat)
                      VALUES ($1, $2, 'claude', 'idle', NOW())";
        let parent = sqlx::query(insert).bind(&parent_key).bind(agent);
        parent.execute(&pool).await.unwrap();
        if seed_agentless_thread {
            let thread = sqlx::query("INSERT INTO sessions (session_key, provider, status, last_heartbeat, channel_id, identity_kind, discord_token_hash)
                VALUES ($1, 'claude', 'idle', NOW(), $2, 'discord_channel', 'discord_0123456789abcdef')")
                .bind(&thread_key).bind(thread_id);
            thread.execute(&pool).await.unwrap();
        }

        let body = serde_json::json!({"session_key": thread_key, "provider": "claude",
            "status": "turn_active", "channel_id": thread_id,
            "identity_kind": "discord_channel", "discord_token_hash": "discord_0123456789abcdef",
            "parent_channel_id": parent_channel});
        let answer = super::super::dispatched_sessions::hook_session(
            State(pg_route_state(pool.clone(), None)),
            Query(Default::default()),
            Json(serde_json::from_value(body).unwrap()),
        );
        assert_eq!(answer.await.unwrap().0, StatusCode::OK, "{thread_key}");
        thread_keys.push(thread_key);
    }

    let listed =
        crate::services::agents::query::load_agent_dispatched_sessions_pg(&pool, agent, None)
            .await
            .unwrap_or_else(|_| panic!("list dispatched sessions for {agent}"));
    let keys: Vec<&str> = listed
        .iter()
        .filter_map(|session| session.session_key.as_deref())
        .collect();
    for thread_key in &thread_keys {
        assert!(
            keys.contains(&thread_key.as_str()),
            "{thread_key}: {keys:?}"
        );
    }
    pool.close().await;
    pg_db.drop().await;
}

async fn seed_session(
    pool: &sqlx::PgPool,
    key: &str,
    status: &str,
    thread: Option<&str>,
    age_secs: i64,
) {
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, status, thread_channel_id,
                               last_heartbeat, created_at)
         VALUES ($1, 'turn-agent', 'claude', $2, $3,
                 NOW() - make_interval(secs => $4), NOW() - INTERVAL '1 hour')",
    )
    .bind(key)
    .bind(status)
    .bind(thread)
    .bind(age_secs as f64)
    .execute(pool)
    .await
    .unwrap();
}

async fn turn_status(channel: u64, seed: &[(&str, &str, Option<&str>, i64)]) -> serde_json::Value {
    let (pg_db, pool) = postgres().await;
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "turn-agent",
        Some(&channel.to_string()),
        None,
    )
    .await;
    for (key, status, thread, age) in seed {
        seed_session(&pool, key, status, *thread, *age).await;
    }
    let state = pg_route_state(pool.clone(), None);
    let (status, Json(body)) =
        super::agent_turn(State(state), Path("turn-agent".into()), Default::default())
            .await
            .unwrap();
    pool.close().await;
    pg_db.drop().await;
    assert_eq!(status, StatusCode::OK);
    body
}

const MAIN: &str = "remote-i8489:AgentDesk-claude-adk-cc";
const THREAD: &str = "remote-i8489:AgentDesk-claude-adk-cc-t1489000000000000001";

#[tokio::test(flavor = "current_thread")]
async fn turn_status_follows_bound_presence_when_session_has_no_channel_pg() {
    const CHANNEL: u64 = 9_307_611;
    let _confirmed = TestConfirmation::new(CHANNEL);
    let source = Fake::new(&[CHANNEL], BUSY);
    let mut supervisor = Supervisor::new(source.clone());
    supervisor.presence(CHANNEL);
    let mut replies = Vec::new();
    for (row, reading) in [("idle", BUSY), ("turn_active", IDLE)] {
        source.set(CHANNEL, reading);
        tick_settled(&supervisor, CHANNEL).await;
        let body = turn_status(CHANNEL, &[(MAIN, row, None, 5)]).await;
        replies.push(serde_json::json!([
            body["turn_presence"]["activity"],
            body["status"],
            body["started_at"],
            body["active_sessions"][0]["session_key"],
        ]));
    }
    assert_eq!(
        replies,
        [
            serde_json::json!(["busy", "turn_active", null, MAIN]),
            serde_json::json!(["idle", "idle", null, null]),
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn turn_status_keeps_a_running_thread_when_the_bound_channel_is_idle_pg() {
    const CHANNEL: u64 = 9_307_612;
    let _confirmed = TestConfirmation::new(CHANNEL);
    let mut supervisor = Supervisor::new(Fake::new(&[CHANNEL], IDLE));
    supervisor.presence(CHANNEL);
    tick_settled(&supervisor, CHANNEL).await;
    let body = turn_status(
        CHANNEL,
        &[
            (MAIN, "idle", None, 5),
            (THREAD, "turn_active", Some(THREAD_ID), 10),
        ],
    )
    .await;
    assert_eq!(body["turn_presence"]["activity"], "idle");
    assert_eq!(body["active_sessions"][0]["session_key"], THREAD);
    assert_eq!(body["session_key"], THREAD);
    assert_eq!(body["thread_channel_id"], THREAD_ID);
    assert_eq!(body["status"], "turn_active");
    assert_eq!(body.get("started_at"), Some(&serde_json::Value::Null));
    assert_eq!(body.get("tool_count"), Some(&serde_json::Value::Null));

    let background = turn_status(CHANNEL, &[(MAIN, "awaiting_bg", None, 5)]).await;
    assert_eq!(background["turn_presence"]["activity"], "idle");
    assert_eq!(background["status"], "awaiting_bg");
    assert_eq!(background["active_sessions"][0]["session_key"], MAIN);
}

#[tokio::test(flavor = "current_thread")]
async fn turn_status_uses_the_busy_channel_session_despite_a_stale_heartbeat_pg() {
    const CHANNEL: u64 = 9_307_613;
    let _confirmed = TestConfirmation::new(CHANNEL);
    let mut supervisor = Supervisor::new(Fake::new(&[CHANNEL], BUSY));
    supervisor.presence(CHANNEL);
    tick_settled(&supervisor, CHANNEL).await;
    let body = turn_status(
        CHANNEL,
        &[
            (THREAD, "idle", Some(THREAD_ID), 5),
            (MAIN, "turn_active", None, 180),
            ("remote-history:old", "turn_active", None, 600),
        ],
    )
    .await;
    assert_eq!(body["turn_presence"]["activity"], "busy");
    assert_eq!(body["status"], "turn_active");
    assert_eq!(body["session_key"], MAIN);
    assert!(body["thread_channel_id"].is_null());
    assert_eq!(body["active_sessions"].as_array().unwrap().len(), 1);
    assert_eq!(body["active_sessions"][0]["session_key"], MAIN);
}

#[tokio::test(flavor = "current_thread")]
async fn turn_status_preserves_the_current_session_with_stale_history_pg() {
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let (pg_db, pool) = postgres().await;
    let agent = "turn-agent";
    let channel: u64 = 1_479_671_303_006_000_000;
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        agent,
        Some(&channel.to_string()),
        None,
    )
    .await;
    seed_session(&pool, MAIN, "idle", None, 5).await;
    let state = pg_route_state(pool.clone(), None);
    let read = || {
        await_within(
            super::agent_turn(State(state.clone()), Path(agent.into()), Default::default()),
            WAIT_CAP,
        )
    };
    let single = read().await;

    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, status, last_heartbeat)
         SELECT 'remote-history:AgentDesk-claude-old-' || n, $1, 'claude',
                CASE WHEN n % 2 = 0 THEN 'disconnected' ELSE 'turn_active' END,
                NOW() - INTERVAL '1 hour'
         FROM generate_series(1, 803) AS n",
    )
    .bind(agent)
    .execute(&pool)
    .await
    .unwrap();
    let with_history = read().await;
    pool.close().await;
    pg_db.drop().await;

    let (status, Json(single)) = single.unwrap();
    let (history_status, Json(with_history)) = with_history.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history_status, status);
    assert_eq!(single["session_key"], MAIN);
    assert_eq!(with_history, single);
}

#[tokio::test(flavor = "current_thread")]
async fn concurrent_channel_and_thread_turns_both_listed_pg() {
    let status = turn_status(
        7_884_891,
        &[
            (MAIN, "turn_active", None, 5),
            (THREAD, "turn_active", Some(THREAD_ID), 10),
            ("remote-i8489:AgentDesk-claude-adk-old", "idle", None, 20),
        ],
    )
    .await;
    assert_eq!(status["status"], "turn_active");
    assert_eq!(status.get("started_at"), Some(&serde_json::Value::Null));
    let listed: Vec<(&str, &str)> = status["active_sessions"]
        .as_array()
        .unwrap_or_else(|| panic!("active_sessions missing: {status}"))
        .iter()
        .map(|session| {
            assert!(session["session_created_at"].is_string(), "{session}");
            assert_eq!(session["status"], "turn_active");
            assert_eq!(session["provider"], "claude");
            let field = |name: &str| session[name].as_str().unwrap_or("-");
            (field("session_key"), field("thread_channel_id"))
        })
        .collect();
    assert_eq!(listed, [(MAIN, "-"), (THREAD, THREAD_ID)], "{status}");
}

#[tokio::test(flavor = "current_thread")]
async fn diagnosis_finds_an_agy_channel_bound_only_by_provider_channels_pg() {
    let (pg_db, pool) = postgres().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id, discord_channel_cc, provider_channels)
         VALUES ('two-ai', 'two-ai', 'claude', '9307101', '9307101', $1)",
    )
    .bind(serde_json::json!({"claude": "9307101", "antigravity": "9307102"}))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, status, channel_id, last_heartbeat)
         VALUES ('two-ai-claude', 'two-ai', 'claude', 'idle', '9307101', NOW()),
                ('two-ai-agy', 'two-ai', 'antigravity', 'idle', '9307102', NOW())",
    )
    .execute(&pool)
    .await
    .unwrap();
    let state = pg_route_state(pool.clone(), None);
    let mut found = Vec::new();
    for channel in ["9307101", "9307102"] {
        let answer = super::agent_diag(State(state.clone()), Path(channel.into())).await;
        found.push(answer.map_or_else(
            |error| error.status().to_string(),
            |(_, Json(body))| body["session_key"].as_str().unwrap().to_string(),
        ));
    }
    pool.close().await;
    pg_db.drop().await;
    assert_eq!(found, ["two-ai-claude", "two-ai-agy"]);
}
