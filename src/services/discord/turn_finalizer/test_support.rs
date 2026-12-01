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
