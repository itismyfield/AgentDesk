pub fn watch_terminal_cleanup_for_idle_queue(
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
    provider: &crate::services::provider::ProviderKind,
    channel: poise::serenity_prelude::ChannelId,
    snapshot: &crate::services::turn_orchestrator::ChannelMailboxSnapshot,
) {
    crate::services::discord::mailbox_ops::handle_idle_queue_guard_skip(
        shared, provider, channel, snapshot,
    );
}

/// Runs `f` on a private runtime root, holding the shared env lock until it ends. Callers run on a
/// `current_thread` runtime, so the guard held across the await never changes threads.
pub async fn with_isolated_runtime_root<F, Fut>(f: F)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let tmp = tempfile::tempdir().expect("create temp runtime dir for turn finalizer test");
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        tmp.path(),
    );
    f().await;
}

#[cfg(unix)]
pub fn manual_inbox() -> (
    super::TurnFinalizer,
    tokio::sync::mpsc::UnboundedReceiver<super::actor_state::FinalizeMsg>,
) {
    let (tx, inbox) = tokio::sync::mpsc::unbounded_channel();
    let finalizer = super::TurnFinalizer {
        tx,
        guarded_finish_residues: Default::default(),
        native_boot_held: Default::default(),
    };
    (finalizer, inbox)
}

#[cfg(unix)]
pub fn missing_tmux_fixture(tmp: &tempfile::TempDir) -> crate::config::TestEnvVarGuard {
    use std::os::unix::fs::PermissionsExt;
    let binary = tmp.path().join("tmux");
    std::fs::write(
        &binary,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$0.calls\"\necho 'no server running on test socket' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(tmp.path())
}

pub fn take_native_orphans(shared: &super::SharedData) -> Vec<(u64, u64)> {
    use super::super::status_panel_orphan_store as orphans;
    let provider = &super::ProviderKind::Claude;
    let pending = orphans::load_pending(provider, &shared.token_hash);
    for &(channel, message) in &pending {
        orphans::remove(provider, &shared.token_hash, channel, message);
    }
    pending
}

#[cfg(unix)]
pub async fn replay_closed_proof(
    shared: &std::sync::Arc<super::SharedData>,
    fixture: &crate::services::tui_input::human_frame::history::v2::native_support::Fixture,
    namespace: &str,
    proof: &serde_json::Value,
) -> Result<bool, String> {
    shared
        .settle_closed(&fixture.history, namespace, &fixture.ticket, proof)
        .await
}

#[cfg(unix)]
pub async fn restore_with_locked_receipt(
    shared: &std::sync::Arc<super::SharedData>,
    plan: super::native_prepare::BootInputs,
    row: &super::super::inflight::InflightTurnState,
) {
    use super::ChannelId;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    let pool = shared.pg_pool.as_ref().unwrap();
    let channel = ChannelId::new(row.channel_id);
    let other = ChannelId::new(row.channel_id + 1);
    let turn = crate::db::turns::discord_turn_id(row.channel_id, row.user_msg_id);
    let mut carried = row.clone();
    carried.provider = "codex".into();
    super::super::receipt_settle::carry_retry_origins(Some(pool), &carried).await;
    plan.restore(shared).await.unwrap();
    let actor = &shared.turn_finalizer;
    assert!(!actor.native_boot_ready(channel).await);
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("UPDATE turns SET provider = 'claude' WHERE turn_id = $1")
        .bind(turn)
        .execute(&mut *lock)
        .await
        .unwrap();
    await_within(
        async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
              WHERE datname = current_database() AND wait_event_type = 'Lock')",
            )
            .fetch_one(pool)
            .await
            .unwrap()
            {
                tokio::task::yield_now().await;
            }
            assert!(actor.native_boot_ready(other).await);
            assert!(!actor.native_boot_ready(channel).await);
            lock.commit().await.unwrap();
            while !actor.native_boot_ready(channel).await {
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
}
