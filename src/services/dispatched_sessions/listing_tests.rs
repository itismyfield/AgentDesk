#![cfg(unix)]

use crate::services::session_host;
use axum::extract::{Query, State};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::host_defer_gate::tests::ScriptedTmux;

use crate::services::dispatched_sessions::{
    ListDispatchedSessionsQuery, list_dispatched_sessions_pg,
};

const REMOVED_DEPARTMENT_FIELDS: [&str; 4] = [
    "department_id",
    "department_name",
    "department_name_ko",
    "department_color",
];

const RECENT: &str = "2100-01-02T03:04:05Z";
const STALE: &str = "2000-01-02T03:04:05Z";

async fn seed_session(
    pool: &PgPool,
    key: &str,
    status: &str,
    heartbeat: Option<&str>,
    dispatch: bool,
) {
    sqlx::query(
        "INSERT INTO sessions
         (session_key, instance_id, agent_id, provider, status, active_dispatch_id,
          model, tokens, cwd, last_heartbeat, session_info, thread_channel_id)
         VALUES ($1, 'listing-node', 'listing-agent', 'claude', $2,
                 CASE WHEN $4 THEN 'listing-dispatch' END,
                 'fixture-model', 321, '/fixture/repo', $3::TEXT::TIMESTAMPTZ,
                 '── phase-gate dispatch ──', '123456789012345')",
    )
    .bind(key)
    .bind(status)
    .bind(heartbeat)
    .bind(dispatch)
    .execute(pool)
    .await
    .expect("seed listing session");
}

async fn seed_joined_rows(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO departments (id, name, name_ko, color)
         VALUES ('listing-department', 'Engineering', '개발', '#123456')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO agents (id, name, department, provider, sprite_number, avatar_emoji)
         VALUES ('listing-agent', 'Listing Agent', 'listing-department', 'claude', 17, '🦊')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO task_dispatches (id, to_agent_id, thread_id)
         VALUES ('listing-dispatch', 'listing-agent', '234567890123456')",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn session_rows(pool: &PgPool) -> Vec<Value> {
    sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

fn assert_no_department_fields(sessions: &[Value]) {
    for session in sessions {
        for key in REMOVED_DEPARTMENT_FIELDS {
            assert!(
                session.get(key).is_none(),
                "session {} contains removed field {key}",
                session["id"]
            );
        }
    }
}

#[tokio::test]
async fn listing_projects_session_activity_and_leaves_rows_unchanged_pg() {
    let runtime_root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    seed_joined_rows(&pool).await;
    for (key, status, heartbeat, dispatch) in [
        (
            "s410-remote:AgentDesk-claude-recent",
            "turn_active",
            Some(RECENT),
            true,
        ),
        (
            "s410-remote:AgentDesk-claude-stale",
            "turn_active",
            Some(STALE),
            true,
        ),
        ("s410-unknown-key-recent", "turn_active", Some(RECENT), true),
        ("s410-unknown-key-stale", "turn_active", None, true),
        (
            "s410-remote:AgentDesk-claude-terminal",
            "aborted",
            Some(RECENT),
            true,
        ),
        (
            "s410-remote:AgentDesk-claude-background",
            "awaiting_bg",
            Some(STALE),
            true,
        ),
        (
            "s410-remote:AgentDesk-claude-idle",
            "idle",
            Some(STALE),
            false,
        ),
    ] {
        seed_session(&pool, key, status, heartbeat, dispatch).await;
    }
    sqlx::query("INSERT INTO sessions (status, tokens) VALUES ('disconnected', 0)")
        .execute(&pool)
        .await
        .unwrap();
    let before = session_rows(&pool).await;
    for include_all in [false, true] {
        let actual = list_dispatched_sessions_pg(&pool, include_all)
            .await
            .unwrap();
        assert_no_department_fields(&actual);
        assert_eq!(actual.len(), if include_all { 8 } else { 3 });
        let recent = actual
            .iter()
            .find(|row| row["session_key"] == "s410-remote:AgentDesk-claude-recent")
            .unwrap();
        assert_eq!(recent["session_info"], "── phase-gate dispatch ──");
        assert_eq!(recent["session_info_raw"], "── phase-gate dispatch ──");
        if include_all {
            let stale = actual
                .iter()
                .find(|row| row["session_key"] == "s410-remote:AgentDesk-claude-stale")
                .unwrap();
            assert_eq!(stale["status"], "idle");
            assert_eq!(stale["status_raw"], "turn_active");
        }
        assert_eq!(recent["resolved_thread_channel_id"], "234567890123456");
        assert_eq!(
            recent["recovery_identifiers"]["thread_channel_id"],
            "234567890123456"
        );
    }
    assert_eq!(session_rows(&pool).await, before);
    assert!(
        tmux.take_calls().is_empty(),
        "remote and unknown keys never probe tmux"
    );
    pool.close().await;
    database.drop().await;
    drop(tmux);
    drop(runtime_root);
}

/// `dispatched_session_new`/`dispatched_session_update` WebSocket payloads
/// no longer project the agent's department, but keep session and avatar fields.
#[tokio::test]
async fn session_event_payload_omits_departments_pg() {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    seed_joined_rows(&pool).await;
    let key = "s410-remote:AgentDesk-claude-event";
    seed_session(&pool, key, "turn_active", Some(RECENT), true).await;
    let payload = crate::db::dispatched_sessions::load_session_event_payload_pg(&pool, key)
        .await
        .unwrap()
        .expect("payload for seeded session");
    assert_no_department_fields(std::slice::from_ref(&payload));
    assert_eq!(payload["session_key"], key);
    assert_eq!(payload["linked_agent_id"], "listing-agent");
    assert_eq!(payload["status"], "turn_active");
    assert_eq!(payload["active_dispatch_id"], "listing-dispatch");
    assert_eq!(payload["sprite_number"], 17);
    assert_eq!(payload["avatar_emoji"], "🦊");
    pool.close().await;
    database.drop().await;
}

#[tokio::test]
async fn agent_status_event_payload_omits_department_pg() {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    seed_joined_rows(&pool).await;
    sqlx::query(
        "UPDATE agents
         SET discord_channel_id = '123456789012345', discord_channel_alt = '123456789012346',
             discord_channel_cc = '123456789012347', discord_channel_cdx = '123456789012348'
         WHERE id = 'listing-agent'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let key = "s410-remote:AgentDesk-claude-event";
    seed_session(&pool, key, "turn_active", Some(RECENT), false).await;

    for (session_key, status) in [
        (key, json!("turn_active")),
        ("missing-session", Value::Null),
    ] {
        let payload = crate::db::dispatched_sessions::load_agent_status_payload_pg(
            &pool,
            "listing-agent",
            session_key,
        )
        .await
        .unwrap()
        .expect("payload for seeded agent");
        assert!(
            payload.get("department").is_none(),
            "agent_status payload contains department"
        );
        assert_eq!(payload["id"], "listing-agent");
        assert_eq!(payload.get("status"), Some(&status));
        assert_eq!(payload["avatar_emoji"], "🦊");
        assert_eq!(payload["discord_channel_id"], "123456789012345");
        assert_eq!(payload["discord_channel_alt"], "123456789012346");
        assert_eq!(payload["discord_channel_cc"], "123456789012347");
        assert_eq!(payload["discord_channel_cdx"], "123456789012348");
        assert_eq!(payload["discord_channel_id_codex"], "123456789012348");
    }
    pool.close().await;
    database.drop().await;
}

#[tokio::test]
async fn listing_marker_refusal_preserves_heartbeat_projection_and_avoids_tmux_pg() {
    let runtime_root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    seed_joined_rows(&pool).await;
    let host = std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .unwrap();
    assert!(host.status.success());
    let host = String::from_utf8(host.stdout).unwrap();
    let host = host.trim();
    for (suffix, marker_kind, heartbeat) in [
        ("herdr-recent", "herdr", RECENT),
        ("herdr-stale", "herdr", STALE),
        ("unknown-recent", "unrecognized-host", RECENT),
        ("unknown-stale", "unrecognized-host", STALE),
    ] {
        let name = format!("AgentDesk-claude-listing-{suffix}");
        let marker = session_host::session_temp_path(&name, "host_kind");
        std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, marker_kind).unwrap();
        seed_session(
            &pool,
            &format!("{host}:{name}"),
            "turn_active",
            Some(heartbeat),
            true,
        )
        .await;
    }
    let before = session_rows(&pool).await;
    for include_all in [false, true] {
        let actual = list_dispatched_sessions_pg(&pool, include_all)
            .await
            .unwrap();
        assert_eq!(actual.len(), if include_all { 4 } else { 2 });
        if include_all {
            assert_eq!(actual[0]["status"], "turn_active");
            assert_eq!(actual[1]["status"], "idle");
            assert_eq!(actual[2]["status"], "turn_active");
            assert_eq!(actual[3]["active_dispatch_id"], Value::Null);
        }
    }
    assert!(
        tmux.take_calls().is_empty(),
        "refused markers never fall back to local tmux"
    );
    let local_key = format!("{host}:AgentDesk-claude-listing-legacy-absent");
    seed_session(&pool, &local_key, "turn_active", Some(RECENT), true).await;
    let actual = list_dispatched_sessions_pg(&pool, true).await.unwrap();
    assert_eq!(actual[4]["session_key"], local_key);
    assert_eq!(actual[4]["status"], "turn_active");
    assert!(
        tmux.take_calls().is_empty(),
        "the unmarked local key is read by its heartbeat"
    );
    assert_eq!(session_rows(&pool).await[..4], before);
    pool.close().await;
    database.drop().await;
    drop(tmux);
    drop(runtime_root);
}

fn app_state(pool: &PgPool) -> crate::server::routes::AppState {
    let config = crate::config::Config::default();
    let broadcast_tx = crate::eventbus::new_broadcast();
    crate::server::routes::AppState {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: Some("listing-node".to_string()),
    }
}

#[tokio::test]
async fn listing_get_and_cluster_owner_summary_consume_the_same_projection_pg() {
    let runtime_root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    seed_joined_rows(&pool).await;
    seed_session(
        &pool,
        "s410-remote:AgentDesk-claude-handler-live",
        "turn_active",
        Some(RECENT),
        true,
    )
    .await;
    seed_session(
        &pool,
        "s410-remote:AgentDesk-claude-handler-stale",
        "turn_active",
        Some(STALE),
        true,
    )
    .await;
    let before = session_rows(&pool).await;
    let state = app_state(&pool);
    for include_all in [false, true] {
        let mut expected = list_dispatched_sessions_pg(&pool, include_all)
            .await
            .unwrap();
        crate::services::cluster::session_routing::enrich_session_owner_routing(
            &mut expected,
            Some("listing-node"),
            &[],
        );
        let (status, body) = crate::server::routes::dispatched_sessions::list_dispatched_sessions(
            State(state.clone()),
            Query(ListDispatchedSessionsQuery {
                include_merged: include_all.then(|| "1".to_string()),
                view: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(
            serde_json::to_value(&body.0).unwrap(),
            json!({"sessions": expected})
        );
    }
    let (status, body) = crate::server::routes::cluster::list_nodes(State(state.clone()))
        .await
        .unwrap();
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(body.0["session_owners"]["total_active_sessions"], 1);
    assert_eq!(body.0["session_owners"]["local"], 1);
    assert_eq!(body.0["session_owner_error"], Value::Null);
    assert_eq!(session_rows(&pool).await, before);
    assert!(tmux.take_calls().is_empty());
    drop(state);
    pool.close().await;
    database.drop().await;
    drop(tmux);
    drop(runtime_root);
}

#[tokio::test]
async fn listing_live_view_includes_idle_and_direct_input_pg() {
    let runtime_root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    seed_joined_rows(&pool).await;

    let host = std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .unwrap();
    assert!(host.status.success());
    let host = String::from_utf8(host.stdout).unwrap();
    let host = host.trim();
    let direct_sessions = [
        ("turn_active", RECENT),
        ("awaiting_bg", STALE),
        ("awaiting_user", STALE),
        ("idle", STALE),
    ];
    let stale_key = format!("{host}:AgentDesk-claude-listing-stale");
    let expired = (chrono::Utc::now() - chrono::Duration::seconds(91)).to_rfc3339();
    seed_session(&pool, &stale_key, "turn_active", Some(&expired), false).await;
    let terminal_statuses = ["aborted", "disconnected"];
    for (status, heartbeat) in direct_sessions {
        let key = format!("{host}:AgentDesk-claude-listing-{status}");
        seed_session(&pool, &key, status, Some(heartbeat), false).await;
    }
    for status in terminal_statuses {
        let key = format!("{host}:AgentDesk-claude-listing-{status}");
        seed_session(&pool, &key, status, Some(RECENT), true).await;
    }

    let state = app_state(&pool);
    for path in [
        "/api/dispatched-sessions?view=live",
        "/api/dispatched-sessions?includeMerged=1&view=live",
    ] {
        let uri = path.parse().unwrap();
        let (status, body) = crate::server::routes::dispatched_sessions::list_dispatched_sessions(
            State(state.clone()),
            Query::try_from_uri(&uri).unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(status, axum::http::StatusCode::OK);
        let calls = tmux.take_calls();
        assert!(calls.is_empty(), "{path} called tmux: {calls:?}");
        let body = serde_json::to_value(body.0).unwrap();
        let sessions = body["sessions"].as_array().unwrap();
        assert_no_department_fields(sessions);
        for (status, _) in direct_sessions {
            let name = format!("AgentDesk-claude-listing-{status}");
            let key = format!("{host}:{name}");
            let row = sessions
                .iter()
                .find(|row| row["session_key"] == key)
                .unwrap_or_else(|| panic!("{path} did not include {key}: {sessions:?}"));
            assert_eq!(row["status"], status);
            assert_eq!(row["active_dispatch_id"], Value::Null);
            assert_eq!(row["owner"]["instance_id"], "listing-node");
            let recovery = &row["recovery_identifiers"];
            assert_eq!(recovery["session_key"], key);
            assert_eq!(recovery["tmux_session"], name);
            assert_eq!(recovery["thread_channel_id"], "123456789012345");
        }
        let stale = sessions
            .iter()
            .find(|row| row["session_key"] == stale_key)
            .unwrap();
        assert_eq!(stale["status"], "idle");
        assert_eq!(stale["status_raw"], "turn_active");
        assert_eq!(
            sessions.len(),
            direct_sessions.len() + 1,
            "{path}: {sessions:?}"
        );
    }

    let uri = "/api/dispatched-sessions?includeMerged=1".parse().unwrap();
    let (status, body) = crate::server::routes::dispatched_sessions::list_dispatched_sessions(
        State(state.clone()),
        Query::try_from_uri(&uri).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(status, axum::http::StatusCode::OK);
    let body = serde_json::to_value(body.0).unwrap();
    let sessions = body["sessions"].as_array().unwrap();
    for status in terminal_statuses {
        assert!(sessions.iter().any(|row| row["status"] == status));
    }
    drop(state);
    pool.close().await;
    database.drop().await;
    drop(tmux);
    drop(runtime_root);
}
