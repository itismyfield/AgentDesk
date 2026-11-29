//! A channel thread session is listed under the agent that owns its parent channel session.

use axum::{Json, extract::State, http::StatusCode};

use super::{TestPostgresDb, install_missing_tmux_probe, test_state};

#[tokio::test(flavor = "current_thread")]
async fn thread_session_hook_lists_under_parent_session_agent_pg() {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (_tmux_probe, _path_guard) = install_missing_tmux_probe();
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let agent = "thread-parent-agent";
    crate::db::agents::insert_agent_channels_for_tests(&pool, agent, Some("7884890"), None).await;
    let host = crate::services::platform::hostname_short();
    let parent_key = format!("{host}:AgentDesk-claude-adk-cc");
    let thread_id = "1500628371829428350";
    let thread_key = format!("{parent_key}-t{thread_id}");
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, status, last_heartbeat)
         VALUES ($1, $2, 'claude', 'idle', NOW())",
    )
    .bind(&parent_key)
    .bind(agent)
    .execute(&pool)
    .await
    .unwrap();

    // The runtime reports a thread turn with the thread's own channel id, which no agent binds.
    let body = serde_json::json!({"session_key": thread_key, "provider": "claude",
        "status": "turn_active", "channel_id": thread_id});
    let answer = super::super::hook_session(
        State(test_state(pool.clone())),
        axum::extract::Query(Default::default()),
        Json(serde_json::from_value(body).unwrap()),
    );
    assert_eq!(answer.await.unwrap().0, StatusCode::OK);

    let listed =
        crate::services::agents::query::load_agent_dispatched_sessions_pg_json(&pool, agent, None)
            .await
            .unwrap_or_else(|_| panic!("list dispatched sessions for {agent}"));
    let keys: Vec<&str> = listed
        .iter()
        .filter_map(|session| session["session_key"].as_str())
        .collect();
    assert!(keys.contains(&thread_key.as_str()), "{keys:?}");
    pool.close().await;
    pg_db.drop().await;
}
