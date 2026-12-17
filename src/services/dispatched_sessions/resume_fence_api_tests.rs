use super::*;
use crate::db::dispatched_sessions::provider_resume_fence as fence;
use crate::db::test_postgres_db::TestPostgresDb;
use std::sync::Arc;

#[tokio::test]
async fn selector_get_hides_fenced_ids_and_returns_the_new_id_after_release_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "CLAUDE_CONFIG_DIR",
        root.path(),
    );
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let old = uuid::Uuid::new_v4().to_string();
    let new = uuid::Uuid::new_v4().to_string();
    let key = "claude/discord_0123456789abcdef/fixture:AgentDesk-claude-fence-api";
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
             channel_id, status, claude_session_id, raw_provider_session_id,
             claude_session_id_recorded_at, provider_resume_fence)
         VALUES ($1, 'claude', 'discord_channel', 'discord_0123456789abcdef',
             '42', 'idle', $2, $2, NOW(), $3)",
    )
    .bind(key)
    .bind(&old)
    .bind(fence::new_payload())
    .execute(&pool)
    .await
    .unwrap();
    let config = crate::config::Config::default();
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = AppState::<()> {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: None,
    };
    let params = || {
        Query(DeleteSessionQuery {
            session_key: key.into(),
            provider: Some("claude".into()),
        })
    };
    let (_, Json(hidden)) = get_claude_session_id(State(state.clone()), params())
        .await
        .unwrap();
    assert_eq!(
        hidden,
        json!({"claude_session_id":null,"session_id":null,"raw_provider_session_id":null})
    );
    let captured = fence::load_by_resolved_key_pg(&pool, key)
        .await
        .unwrap()
        .unwrap();
    assert!(fence::release_pg(&pool, &captured, &new).await.unwrap());
    sqlx::query(
        "UPDATE sessions SET status = 'turn_active', active_dispatch_id = 'fixture-active',
             active_turn_nonce = 'fixture-successor', last_heartbeat = NOW() - INTERVAL '7 hours'
         WHERE session_key = $1",
    )
    .bind(key)
    .execute(&pool)
    .await
    .unwrap();
    let row = || {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT to_jsonb(s) FROM sessions s WHERE session_key = $1",
        )
        .bind(key)
        .fetch_one(&pool)
    };
    let before_get = row().await.unwrap();
    let (_, Json(visible)) = get_claude_session_id(State(state.clone()), params())
        .await
        .unwrap();
    assert_eq!(visible["claude_session_id"], new);
    assert_eq!(visible["session_id"], new);
    assert_eq!(visible["raw_provider_session_id"], new);
    assert_eq!(row().await.unwrap(), before_get);
    sqlx::query("UPDATE sessions SET provider_resume_fence='{}'::jsonb WHERE session_key=$1")
        .bind(key)
        .execute(&pool)
        .await
        .unwrap();
    assert!(get_claude_session_id(State(state), params()).await.is_err());
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn o_home_move_starts_fresh_instead_of_resuming_the_previous_node_pg() {
    use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let key = "codex/discord_0123456789abcdef/fixture:AgentDesk-codex-home";
    let selector = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
            channel_id, status, instance_id, claude_session_id, raw_provider_session_id)
         VALUES ($1, 'codex', 'discord_channel', 'discord_0123456789abcdef',
            '42', 'idle', 'gateway', $2, $2)",
    )
    .bind(key)
    .bind(&selector)
    .execute(&pool)
    .await
    .unwrap();
    for home in ["gateway", "worker"] {
        let config = serde_json::from_value(json!({
            "server": {},
            "cluster": {"enabled": true, "instance_id": home, "gateway_preferred_instance_id": "gateway"},
            "agents": [{"id": "one", "name": "One", "o_home": home,
                "channels": {"codex": {"id": "42", "runtime": "tui"}}}],
            "tui_o": {"writer": {"channels": [42]}}
        })).unwrap();
        let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = AppState::<()> {
            pg_pool: Some(pool.clone()),
            config: Arc::new(config),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: None,
            cluster_instance_id: Some(home.into()),
        };
        let params = Query(DeleteSessionQuery {
            session_key: key.into(),
            provider: Some("codex".into()),
        });
        let (_, Json(ids)) = get_claude_session_id(State(state), params).await.unwrap();
        for field in ["session_id", "claude_session_id", "raw_provider_session_id"] {
            assert_eq!(
                ids[field].as_str(),
                (home == "gateway").then_some(selector.as_str())
            );
        }
    }
    pool.close().await;
    db.drop().await;
}
