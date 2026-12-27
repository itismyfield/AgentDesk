use super::*;
use crate::server::routes::api_transport_tests::pg_route_state;
use crate::services::discord::host_defer_gate::tests::{ScriptedTmux, postgres};
use axum::{
    extract::{Path, State},
    http::StatusCode,
};
use sqlx::Row;

const SYNTHETIC_CHANNEL_ID: &str = "100000000000000003";

async fn seed(pool: &sqlx::PgPool) {
    sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ('evidence-agent', 'evidence', 'claude', $1)")
        .bind(SYNTHETIC_CHANNEL_ID)
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, channel_id, status, last_heartbeat, claude_session_id, raw_provider_session_id) VALUES ('evidence-agent', 'claude', 'claude/evidence/host:AgentDesk-claude-evidence', $1, 'turn_active', NOW() - INTERVAL '7 hours', 'legacy-selector', 'native-selector')")
        .bind(SYNTHETIC_CHANNEL_ID)
        .execute(pool).await.unwrap();
}

async fn statuses(pool: &sqlx::PgPool) -> (String, chrono::DateTime<chrono::Utc>) {
    let row = sqlx::query("SELECT status, last_heartbeat FROM sessions WHERE session_key = 'claude/evidence/host:AgentDesk-claude-evidence'")
        .fetch_one(pool).await.unwrap();
    (row.get("status"), row.get("last_heartbeat"))
}

#[tokio::test]
async fn session_evidence_stale_working_pending_is_observation_only_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    tmux.fail_probes(true);
    assert!(
        !crate::services::platform::tmux::has_session("AgentDesk-claude-evidence"),
        "poisoned executable must fail"
    );
    tmux.take_calls();
    let (db, pool) = postgres().await;
    seed(&pool).await;
    let before = statuses(&pool).await;
    let state = pg_route_state(pool.clone(), None);
    let mut events = state.broadcast_tx.subscribe();
    for identifier in ["evidence-agent", SYNTHETIC_CHANNEL_ID] {
        let body = get(State(state.clone()), Path(identifier.into()))
            .await
            .unwrap()
            .0;
        assert_eq!(body.agent_id, "evidence-agent");
        assert_eq!(body.channel_id.as_deref(), Some(SYNTHETIC_CHANNEL_ID));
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
async fn session_evidence_ambiguous_owner_and_sessions_fail_closed_pg() {
    let (db, pool) = postgres().await;
    seed(&pool).await;
    let state = pg_route_state(pool.clone(), None);
    sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ('other-agent', 'other', 'claude', $1)")
        .bind(SYNTHETIC_CHANNEL_ID)
        .execute(&pool).await.unwrap();
    assert_eq!(
        get(State(state.clone()), Path(SYNTHETIC_CHANNEL_ID.into()))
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
    sqlx::query("UPDATE sessions SET channel_id = $1, status = 'idle' WHERE session_key = 'unrelated-channel'")
        .bind(SYNTHETIC_CHANNEL_ID)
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
async fn session_evidence_ended_legacy_key_is_not_ambiguous_pg() {
    use crate::services::discord::{host_teardown_fixture_test_host::runtime, session_locator};
    use crate::services::provider::ProviderKind;

    let root = crate::config::TestRuntimeRootGuard::new();
    let _claude_config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "CLAUDE_CONFIG_DIR",
        root.path(),
    );
    let (db, pool) = postgres().await;
    seed(&pool).await;
    let mut state = pg_route_state(pool.clone(), None);
    let (shared, registry) = runtime(&pool).await;
    let pane = "AgentDesk-claude-evidence-cc";
    let [key, _] =
        session_locator::candidates(None, &shared.token_hash, &ProviderKind::Claude, pane, None)
            .await
            .expect("local rebind key");
    sqlx::query("UPDATE sessions SET session_key = $1, last_heartbeat = NOW()")
        .bind(&key)
        .execute(&pool)
        .await
        .unwrap();
    crate::services::agents::query::mark_session_disconnected_pg(&pool, &key).await;
    let body = get(State(state.clone()), Path("evidence-agent".into()))
        .await
        .unwrap()
        .0;
    assert!(body.session_key.is_none() && body.raw_provider_session_id.is_none());

    let native_id = "48fdb7f3-5340-4000-8000-000000008519";
    sqlx::query("UPDATE sessions SET raw_provider_session_id = $1, status = 'idle', last_heartbeat = NOW() WHERE session_key = $2")
        .bind(native_id).bind(&key).execute(&pool).await.unwrap();
    state.health_registry = Some(registry);
    let body = get(State(state.clone()), Path("evidence-agent".into()))
        .await
        .unwrap()
        .0;
    assert_eq!(body.session_key.as_deref(), Some(key.as_str()));
    assert_eq!(body.raw_provider_session_id.as_deref(), Some(native_id));

    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, channel_id, status, raw_provider_session_id) VALUES ('evidence-agent', 'claude', 'host:AgentDesk-claude-evidence-legacy', $1, 'disconnected', 'legacy-native')")
        .bind(SYNTHETIC_CHANNEL_ID)
        .execute(&pool).await.unwrap();
    for identifier in ["evidence-agent", SYNTHETIC_CHANNEL_ID] {
        let body = get(State(state.clone()), Path(identifier.into()))
            .await
            .unwrap()
            .0;
        assert_eq!(body.raw_provider_session_id.as_deref(), Some(native_id));
    }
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
    sqlx::query("UPDATE agents SET discord_channel_alt = ' 101 ', discord_channel_cdx = ' ', provider_channels = $1 WHERE id = 'evidence-agent'")
        .bind(serde_json::json!({"antigravity": " 102 "}))
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, status, raw_provider_session_id) VALUES ('evidence-agent', 'claude', 'unbound-history', 'idle', 'history-native')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, channel_id, status, raw_provider_session_id) VALUES
        ('evidence-agent', 'codex', 'codex-bound', '101', 'idle', 'codex-native'),
        ('evidence-agent', 'antigravity', 'agy-bound', '102', 'idle', 'agy-native')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, channel_id, status, identity_kind, raw_provider_session_id) VALUES ('evidence-agent', 'claude', 'scheduled-classified', $1, 'idle', 'scheduled_snapshot', 'scheduled-native'), ('evidence-agent', 'claude', 'claude/hash/host:AgentDesk-claude-scheduled-smsg_abc', $1, 'idle', NULL, 'scheduled-legacy')")
        .bind(SYNTHETIC_CHANNEL_ID)
        .execute(&pool).await.unwrap();
    let state = pg_route_state(pool.clone(), None);
    let primary = get(State(state.clone()), Path("evidence-agent".into()))
        .await
        .unwrap()
        .0;
    assert_eq!(
        primary.raw_provider_session_id.as_deref(),
        Some("native-selector")
    );
    for (provider, channel, native) in [
        ("codex", "101", "codex-native"),
        ("antigravity", "102", "agy-native"),
    ] {
        let alt = get(State(state.clone()), Path(channel.into()))
            .await
            .unwrap()
            .0;
        assert_eq!(alt.agent_id, "evidence-agent");
        assert_eq!(alt.provider.as_deref(), Some(provider));
        assert_eq!(alt.raw_provider_session_id.as_deref(), Some(native));
        sqlx::query("UPDATE agents SET provider = $1 WHERE id = 'evidence-agent'")
            .bind(provider)
            .execute(&pool)
            .await
            .unwrap();
        let primary = get(State(state.clone()), Path("evidence-agent".into()))
            .await
            .unwrap()
            .0;
        assert_eq!(primary.channel_id.as_deref(), Some(channel));
        assert_eq!(primary.raw_provider_session_id.as_deref(), Some(native));
    }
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
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    let (db, pool) = postgres().await;
    let parent_key = "background-parent";
    let parent_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, active_children)
         VALUES ($1, 'claude', 'awaiting_bg', 1) RETURNING id",
    )
    .bind(parent_key)
    .fetch_one(&pool)
    .await
    .unwrap();
    let open_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (
             session_key, provider, status, parent_session_id, spawned_at, purpose, created_at
         ) VALUES ($1, 'claude', 'turn_active', $2, NOW(), 'Agent', NOW())
         RETURNING id",
    )
    .bind(format!("{parent_key}:child:open"))
    .bind(parent_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let closed_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (
             session_key, provider, status, parent_session_id, spawned_at, closed_at, purpose, created_at
         ) VALUES ($1, 'claude', 'idle', $2, NOW(), NOW(), 'Agent', NOW())
         RETURNING id",
    )
    .bind(format!("{parent_key}:child:closed"))
    .bind(parent_id)
    .fetch_one(&pool)
    .await
    .unwrap();

    let state = pg_route_state(pool.clone(), None);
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
