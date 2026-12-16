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

#[cfg(unix)]
pub fn advance_closed_placeholder(channel: u64, message: u64) {
    use super::super::inflight;
    let read =
        || inflight::load_inflight_state_read_only(&super::ProviderKind::Claude, channel).unwrap();
    let mut row = read();
    row.current_msg_id = message;
    inflight::save_inflight_state(&row).unwrap();
    assert!(read().save_generation > row.save_generation);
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
