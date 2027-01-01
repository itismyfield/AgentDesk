#[cfg(unix)]
use super::*;
use crate::domain::ids::ChannelId;

#[cfg(unix)]
pub(super) async fn seed_worker(pool: &sqlx::PgPool, instance: &str, status: &str) {
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at)
         VALUES ($1, $2, $3, NOW())",
    )
    .bind(instance)
    .bind(status)
    .bind(serde_json::json!({"intake_worker": {"enabled": true, "providers": ["codex"], "features": ["preserve_on_cancel_v1"]}}))
    .execute(pool)
    .await
    .unwrap();
}

#[cfg(unix)]
async fn refused_fast_save(shared: &Arc<SharedData>, channel: ChannelId) -> std::io::Error {
    let provider = &ProviderKind::Codex;
    let save = update_channel_fast_mode(shared, "test-token", channel, provider, true, channel);
    let error = save.await.unwrap_err();
    let saved = crate::services::chat::settings::load_bot_settings("test-token");
    assert!(saved.channel_fast_modes.is_empty());
    assert!(saved.channel_fast_mode_reset_pending.is_empty());
    error
}

#[cfg(unix)]
#[tokio::test]
async fn truthful_offline_idle_owner_is_stale_and_does_not_override_local_owner_pg() {
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
    let scratch = tempfile::tempdir().unwrap();
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &scratch.path().join("missing.yaml"),
    );
    let (db, pool) = crate::services::chat::host_defer_gate::tests::postgres().await;
    seed_worker(&pool, "offline-owner", "offline").await;
    sqlx::query("INSERT INTO sessions (session_key, provider, channel_id, instance_id, status) VALUES ('offline-setting-owner', 'codex', '648670', 'offline-owner', 'idle')")
        .execute(&pool).await.unwrap();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    let channel = ChannelId::new(648670);
    let error = refused_fast_save(&shared, channel).await;
    let notice = error.to_string();
    assert!(
        notice.contains("소유 기록이 남아 있어 설정을 바꾸지 않았어요."),
        "{notice}"
    );
    assert!(notice.contains("offline-owner"), "{notice}");
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    sqlx::query("INSERT INTO sessions (session_key, provider, channel_id, instance_id, status) VALUES ('local-setting-owner', 'codex', '648670', $1, 'idle')")
        .bind(local).execute(&pool).await.unwrap();
    shared
        .check_settings_owner(&ProviderKind::Codex, channel)
        .await
        .unwrap();
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn truthful_active_intake_owner_without_session_is_refused_pg() {
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
    let scratch = tempfile::tempdir().unwrap();
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &scratch.path().join("missing.yaml"),
    );
    let (db, pool) = crate::services::chat::host_defer_gate::tests::postgres().await;
    sqlx::query("INSERT INTO intake_session_owners (provider, raw_channel_id, owner_instance_id, generation) VALUES ('codex', '648671', 'intake-only-owner', 0)")
        .execute(&pool).await.unwrap();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    let channel = ChannelId::new(648671);
    let error = refused_fast_save(&shared, channel).await;
    assert!(
        error
            .to_string()
            .contains("컴퓨터 `intake-only-owner`가 맡은"),
        "{error}"
    );
    let sessions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE channel_id = '648671'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sessions, 0);
    pool.close().await;
    db.drop().await;
}
