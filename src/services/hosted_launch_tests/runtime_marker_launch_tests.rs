use super::*;
use crate::services::session_host;

#[tokio::test(flavor = "multi_thread")]
async fn i8069_fresh_codex_launch_removes_inherited_runtime_before_create_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _namespace = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "TMUX_TMPDIR",
        &root.path().canonicalize().unwrap(),
    );
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let host = core();
    let mut launch = launch(Some(endpoint(&host)));
    launch.owner.provider = "codex".into();
    launch.owner.logical_key = "AgentDesk-codex-fresh-marker-fixture".into();
    let owner = &launch.owner;
    let key = format!(
        "codex/{}/test-node:{}",
        owner.discord_token_hash, owner.logical_key
    );
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'codex', 'idle', 'discord_channel', $2, $3)")
        .bind(&key)
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .execute(&pool).await.unwrap();
    let runtime = std::path::PathBuf::from(session_host::session_temp_path(
        &owner.logical_key,
        crate::services::tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT,
    ));
    std::fs::write(&runtime, "codex_tui").unwrap();

    let at_create = runtime.clone();
    host.world().on_create = Some(Box::new(move |_| {
        assert!(
            !at_create.exists(),
            "provider create inherited the old TUI runtime hint"
        );
    }));
    let result = start_session(&pool, launch, command, None).await;
    assert!(
        matches!(result, Ok(HostedLaunchOutcome::Launched { .. })),
        "{result:?}"
    );
    assert_eq!(host.world().sessions.len(), 1);
    assert!(!runtime.exists());
    pool.close().await;
    db.drop().await;
}
