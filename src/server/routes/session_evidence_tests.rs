use super::*;
use crate::services::discord::host_defer_gate::tests::{ScriptedTmux, postgres};
use axum::{
    extract::{Path, State},
    http::StatusCode,
};
use sqlx::Row;
use std::sync::Arc;

fn state(pool: sqlx::PgPool) -> AppState {
    let config = crate::config::Config::default();
    let broadcast_tx = crate::eventbus::new_broadcast();
    AppState {
        pg_pool: Some(pool),
        engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: None,
    }
}

async fn seed(pool: &sqlx::PgPool) {
    sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ('evidence-agent', 'evidence', 'claude', '1509350490461180105')")
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO task_dispatches (id, status) VALUES ('evidence-dispatch', 'pending')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, channel_id, status, active_dispatch_id, last_heartbeat, claude_session_id, raw_provider_session_id) VALUES ('evidence-agent', 'claude', 'claude/evidence/host:AgentDesk-claude-evidence', '1509350490461180105', 'turn_active', 'evidence-dispatch', NOW() - INTERVAL '7 hours', 'legacy-selector', 'native-selector')")
        .execute(pool).await.unwrap();
}

async fn statuses(pool: &sqlx::PgPool) -> (String, Option<String>, String) {
    let row = sqlx::query("SELECT s.status, s.active_dispatch_id, d.status AS dispatch_status FROM sessions s CROSS JOIN task_dispatches d WHERE s.session_key = 'claude/evidence/host:AgentDesk-claude-evidence' AND d.id = 'evidence-dispatch'")
        .fetch_one(pool).await.unwrap();
    (
        row.get("status"),
        row.get("active_dispatch_id"),
        row.get("dispatch_status"),
    )
}

#[tokio::test]
async fn session_evidence_stale_working_pending_is_observation_only_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    tmux.fail_probes(true);
    assert!(
        crate::services::platform::tmux::version().is_err(),
        "poisoned executable must fail"
    );
    tmux.take_calls();
    let (db, pool) = postgres().await;
    seed(&pool).await;
    let before = statuses(&pool).await;
    let state = state(pool.clone());
    let mut events = state.broadcast_tx.subscribe();
    for identifier in ["evidence-agent", "1509350490461180105"] {
        let body = get(State(state.clone()), Path(identifier.into()))
            .await
            .unwrap()
            .0;
        assert_eq!(body.agent_id, "evidence-agent");
        assert_eq!(body.channel_id.as_deref(), Some("1509350490461180105"));
        assert_eq!(
            body.raw_provider_session_id.as_deref(),
            Some("native-selector")
        );
        assert_eq!(statuses(&pool).await, before, "observer mutated stale rows");
    }
    assert!(
        tmux.take_calls().is_empty(),
        "observer must never execute a tmux probe"
    );
    assert!(matches!(
        events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn session_evidence_missing_raw_identity_is_null_pg() {
    let (db, pool) = postgres().await;
    seed(&pool).await;
    sqlx::query("UPDATE sessions SET raw_provider_session_id = NULL")
        .execute(&pool)
        .await
        .unwrap();
    let body = get(State(state(pool.clone())), Path("evidence-agent".into()))
        .await
        .unwrap()
        .0;
    assert!(
        body.raw_provider_session_id.is_none(),
        "legacy selector cannot replace missing raw identity"
    );
    assert!(serde_json::to_value(body).unwrap()["raw_provider_session_id"].is_null());
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn session_evidence_ambiguous_owner_and_sessions_fail_closed_pg() {
    let (db, pool) = postgres().await;
    seed(&pool).await;
    let state = state(pool.clone());
    sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ('other-agent', 'other', 'claude', '1509350490461180105')")
        .execute(&pool).await.unwrap();
    assert_eq!(
        get(State(state.clone()), Path("1509350490461180105".into()))
            .await
            .unwrap_err()
            .status(),
        StatusCode::CONFLICT
    );
    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, channel_id, raw_provider_session_id) VALUES ('evidence-agent', 'claude', 'unrelated-channel', '999', 'unrelated-native')")
        .execute(&pool).await.unwrap();
    assert_eq!(
        get(State(state.clone()), Path("evidence-agent".into()))
            .await
            .unwrap()
            .0
            .raw_provider_session_id
            .as_deref(),
        Some("native-selector")
    );
    sqlx::query("UPDATE sessions SET channel_id = '1509350490461180105', status = 'idle' WHERE session_key = 'unrelated-channel'")
        .execute(&pool).await.unwrap();
    assert_eq!(
        get(State(state), Path("evidence-agent".into()))
            .await
            .unwrap_err()
            .status(),
        StatusCode::CONFLICT
    );
    pool.close().await;
    db.drop().await;
}

// Category ① (#8519 RED→GREEN): a disconnected legacy key on the bound channel made every
// GET 409, and once every row ended the newest legacy key resurfaced; ended rows are
// never evidence (all ended → null identity), while two live rows still conflict.
// A successful manual rebind restores evidence for the stopped session before its next turn.
#[tokio::test]
async fn session_evidence_ended_legacy_key_is_not_ambiguous_pg() {
    use crate::services::discord::{
        host_teardown_fixture_test_host::runtime, rest_for_test, session_locator,
        test_fixtures::discord_http::MockDiscord,
    };
    use crate::services::provider::ProviderKind;
    use axum::{body::to_bytes, extract::ConnectInfo, http::HeaderMap};

    let root = crate::config::TestRuntimeRootGuard::new();
    let _claude_config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "CLAUDE_CONFIG_DIR",
        root.path(),
    );
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    seed(&pool).await;
    let mut state = state(pool.clone());
    let (shared, registry) = runtime(&pool).await;
    let pane = "AgentDesk-claude-evidence-cc";
    let [key, _] =
        session_locator::candidates(None, &shared.token_hash, &ProviderKind::Claude, pane, None)
            .expect("local rebind key");
    sqlx::query("UPDATE sessions SET session_key = $1, last_heartbeat = NOW()")
        .bind(&key)
        .execute(&pool)
        .await
        .unwrap();
    tmux.live(pane);
    let (status, stop) = super::super::agents::stop_agent_turn(
        State(state.clone()),
        Path("evidence-agent".into()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", stop.0);
    let body = get(State(state.clone()), Path("evidence-agent".into()))
        .await
        .unwrap()
        .0;
    assert!(body.session_key.is_none() && body.raw_provider_session_id.is_none());

    let native_id = "48fdb7f3-5340-4000-8000-000000008519";
    let projects = root.path().join("projects");
    std::fs::create_dir(&projects).unwrap();
    let transcript = projects.join(format!("{native_id}.jsonl"));
    std::fs::write(
        &transcript,
        format!("{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"{native_id}\"}}\n"),
    )
    .unwrap();
    let discord = MockDiscord::start().await;
    let _rest = rest_for_test(discord.http.clone());
    state.health_registry = Some(registry);
    let rebind = super::super::health_api::rebind_inflight_handler(
        State(state.clone()),
        ConnectInfo("127.0.0.1:1234".parse().unwrap()),
        HeaderMap::new(),
        serde_json::json!({
            "provider": "claude", "channel_id": "1509350490461180105",
            "tmux_session": pane, "output_path": transcript, "session_id": native_id,
        })
        .to_string()
        .into(),
    )
    .await;
    let status = rebind.status();
    let bytes = to_bytes(rebind.into_body(), 1 << 20).await.unwrap();
    let response: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["watcher_spawned"], true);
    let body = get(State(state.clone()), Path("evidence-agent".into()))
        .await
        .unwrap()
        .0;
    assert_eq!(body.session_key.as_deref(), Some(key.as_str()));
    assert_eq!(body.raw_provider_session_id.as_deref(), Some(native_id));

    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, channel_id, status, raw_provider_session_id) VALUES ('evidence-agent', 'claude', 'host:AgentDesk-claude-evidence-legacy', '1509350490461180105', 'disconnected', 'legacy-native')")
        .execute(&pool).await.unwrap();
    for identifier in ["evidence-agent", "1509350490461180105"] {
        let body = get(State(state.clone()), Path(identifier.into()))
            .await
            .unwrap()
            .0;
        assert_eq!(body.raw_provider_session_id.as_deref(), Some(native_id));
    }
    // Stopping the live turn must not resurrect the ended legacy key's native ID.
    crate::services::agents::query::mark_session_disconnected_pg(&pool, &key).await;
    let body = get(State(state.clone()), Path("evidence-agent".into()))
        .await
        .unwrap()
        .0;
    assert!(body.session_key.is_none() && body.raw_provider_session_id.is_none());
    sqlx::query("UPDATE sessions SET status = 'idle'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        get(State(state), Path("evidence-agent".into()))
            .await
            .unwrap_err()
            .status(),
        StatusCode::CONFLICT
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn session_evidence_provider_channels_ignore_unbound_history_pg() {
    let (db, pool) = postgres().await;
    seed(&pool).await;
    sqlx::query("UPDATE agents SET discord_channel_alt = ' 101 ', discord_channel_cdx = ' ' WHERE id = 'evidence-agent'")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, status, raw_provider_session_id) VALUES ('evidence-agent', 'claude', 'unbound-history', 'idle', 'history-native')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, channel_id, status, raw_provider_session_id) VALUES ('evidence-agent', 'codex', 'codex-bound', '101', 'idle', 'codex-native')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, channel_id, status, identity_kind, raw_provider_session_id) VALUES ('evidence-agent', 'claude', 'scheduled-classified', '1509350490461180105', 'idle', 'scheduled_snapshot', 'scheduled-native'), ('evidence-agent', 'claude', 'claude/hash/host:AgentDesk-claude-scheduled-smsg_abc', '1509350490461180105', 'idle', NULL, 'scheduled-legacy')")
        .execute(&pool).await.unwrap();
    let state = state(pool.clone());
    let primary = get(State(state.clone()), Path("evidence-agent".into()))
        .await
        .unwrap()
        .0;
    assert_eq!(
        primary.raw_provider_session_id.as_deref(),
        Some("native-selector")
    );
    let alt = get(State(state.clone()), Path("101".into()))
        .await
        .unwrap()
        .0;
    assert_eq!(alt.provider.as_deref(), Some("codex"));
    assert_eq!(alt.raw_provider_session_id.as_deref(), Some("codex-native"));
    sqlx::query("UPDATE agents SET provider = 'codex' WHERE id = 'evidence-agent'")
        .execute(&pool)
        .await
        .unwrap();
    let primary = get(State(state.clone()), Path("evidence-agent".into()))
        .await
        .unwrap()
        .0;
    assert_eq!(primary.channel_id.as_deref(), Some("101"));
    assert_eq!(
        primary.raw_provider_session_id.as_deref(),
        Some("codex-native")
    );
    sqlx::query("UPDATE agents SET provider = 'claude' WHERE id = 'evidence-agent'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET channel_id = '999' WHERE session_key = 'claude/evidence/host:AgentDesk-claude-evidence'")
        .execute(&pool).await.unwrap();
    let absent = get(State(state), Path("evidence-agent".into()))
        .await
        .unwrap()
        .0;
    assert!(
        absent.raw_provider_session_id.is_none(),
        "scheduled/free-slot rows cannot replace fixed evidence"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn list_sessions_hides_closed_background_children_pg() {
    use crate::db::session_observability::{
        BackgroundChildSpawn, close_background_child_pg, insert_background_child_pg,
    };
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    let (db, pool) = postgres().await;
    let parent_key = "background-parent";
    let parent_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status)
         VALUES ($1, 'claude', 'awaiting_bg') RETURNING id",
    )
    .bind(parent_key)
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut spawn = BackgroundChildSpawn {
        parent_session_key: parent_key.to_owned(),
        provider: Some("claude".to_owned()),
        tool_name: "Agent".to_owned(),
        tool_input: String::new(),
        tool_use_id: Some("open".to_owned()),
    };
    let open_id = insert_background_child_pg(&pool, &spawn)
        .await
        .unwrap()
        .unwrap();
    spawn.tool_use_id = Some("closed".to_owned());
    let closed_id = insert_background_child_pg(&pool, &spawn)
        .await
        .unwrap()
        .unwrap();
    assert!(
        close_background_child_pg(&pool, closed_id, "idle")
            .await
            .unwrap()
    );

    let state = state(pool.clone());
    let app = super::super::domains::runtime::router(state.clone()).with_state(state);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/sessions")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    pool.close().await;
    db.drop().await;

    let sessions = body["sessions"].as_array().expect("sessions list");
    let lists = |id| {
        sessions
            .iter()
            .any(|session| session["id"].as_i64() == Some(id))
    };
    assert!(lists(parent_id), "list must show the parent session");
    assert!(lists(open_id), "list must show the open background child");
    assert!(
        !lists(closed_id),
        "list must hide the closed background child"
    );
}
