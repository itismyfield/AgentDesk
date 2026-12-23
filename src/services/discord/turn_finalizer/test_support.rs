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
    };
    (finalizer, inbox)
}

#[cfg(unix)]
pub fn register_ended_process(token: &crate::services::provider::CancelToken) {
    use crate::services::process::reaping::CommandReapExt;
    let mut child = std::process::Command::new("/bin/cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn_reaping()
        .unwrap();
    token.store_child_pid(child.id());
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}
