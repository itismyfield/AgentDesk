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
pub fn register_running_process(
    token: &crate::services::provider::CancelToken,
) -> crate::services::process::reaping::ReapingChild {
    use crate::services::process::reaping::CommandReapExt;
    let child = std::process::Command::new("/bin/cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn_reaping()
        .unwrap();
    token.store_child_pid(child.id());
    child
}

#[cfg(unix)]
pub fn end_process(mut child: crate::services::process::reaping::ReapingChild) {
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

#[cfg(unix)]
pub fn register_ended_process(token: &crate::services::provider::CancelToken) {
    end_process(register_running_process(token));
}
