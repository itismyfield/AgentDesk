#[cfg(unix)]
use super::*;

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
#[tokio::test]
async fn truthful_offline_idle_owner_is_stale_and_does_not_override_local_owner_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
    let scratch = tempfile::tempdir().unwrap();
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &scratch.path().join("missing.yaml"),
    );
    let (db, pool) = crate::services::discord::host_defer_gate::tests::postgres().await;
    seed_worker(&pool, "offline-owner", "offline").await;
    sqlx::query("INSERT INTO sessions (session_key, provider, channel_id, instance_id, status) VALUES ('offline-setting-owner', 'codex', '648670', 'offline-owner', 'idle')")
        .execute(&pool).await.unwrap();
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = serenity::ChannelId::new(648670);
    let error = shared
        .check_settings_owner(&ProviderKind::Codex, channel)
        .await
        .unwrap_err();
    let notice = error.to_string();
    assert!(notice.contains("정리되지 않은 소유 기록"), "{notice}");
    assert!(notice.contains("offline-owner"), "{notice}");
    assert!(
        !shared
            .overrides
            .model_session_reset_pending
            .contains(&channel)
    );
    assert!(
        shared
            .settings
            .read()
            .await
            .channel_fast_mode_reset_pending
            .is_empty()
    );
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
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
    let scratch = tempfile::tempdir().unwrap();
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &scratch.path().join("missing.yaml"),
    );
    let (db, pool) = crate::services::discord::host_defer_gate::tests::postgres().await;
    sqlx::query("INSERT INTO intake_session_owners (provider, raw_channel_id, owner_instance_id, generation) VALUES ('codex', '648671', 'intake-only-owner', 0)")
        .execute(&pool).await.unwrap();
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = serenity::ChannelId::new(648671);
    let error = shared
        .check_settings_owner(&ProviderKind::Codex, channel)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("노드 `intake-only-owner` 소유"),
        "{error}"
    );
    let sessions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE channel_id = '648671'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sessions, 0);
    assert!(
        !shared
            .overrides
            .model_session_reset_pending
            .contains(&channel)
    );
    assert!(
        shared
            .settings
            .read()
            .await
            .channel_fast_mode_reset_pending
            .is_empty()
    );
    pool.close().await;
    db.drop().await;
}
