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
