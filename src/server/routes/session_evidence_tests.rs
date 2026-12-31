use super::*;
use crate::server::routes::api_transport_tests::pg_route_state;
use crate::services::chat::host_defer_gate::tests::postgres;
use axum::{
    extract::{Path, State},
    http::StatusCode,
};

const SYNTHETIC_CHANNEL_ID: &str = "100000000000000003";

async fn seed(pool: &sqlx::PgPool) {
    sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ('evidence-agent', 'evidence', 'claude', $1)")
        .bind(SYNTHETIC_CHANNEL_ID)
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (agent_id, provider, session_key, channel_id, status, last_heartbeat, claude_session_id, raw_provider_session_id) VALUES ('evidence-agent', 'claude', 'claude/evidence/host:AgentDesk-claude-evidence', $1, 'turn_active', NOW() - INTERVAL '7 hours', 'legacy-selector', 'native-selector')")
        .bind(SYNTHETIC_CHANNEL_ID)
        .execute(pool).await.unwrap();
}

async fn disconnect(pool: &sqlx::PgPool, key: &str) {
    sqlx::query("UPDATE sessions SET status = 'disconnected', claude_session_id = NULL, raw_provider_session_id = NULL WHERE session_key = $1")
        .bind(key).execute(pool).await.unwrap();
}

#[tokio::test]
async fn session_evidence_ended_legacy_key_is_not_ambiguous_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::{host_teardown_fixture_test_host::runtime, session_locator};

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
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
    disconnect(&pool, &key).await;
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
    disconnect(&pool, &key).await;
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
