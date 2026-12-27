#[cfg(unix)]
#[test]
fn dcserver_children_do_not_inherit_malloc_stack_logging() {
    use crate::config::TestEnvVarGuard;
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let keys = ["MallocStackLogging", "MallocStackLoggingNoCompact"];
    let _restore = keys.map(|key| {
        TestEnvVarGuard::set_value_after_shared_test_env_lock(key, std::ffi::OsStr::new("1"))
    });

    super::drop_child_env();

    let output = std::process::Command::new("env").output().unwrap();
    let inherited = String::from_utf8_lossy(&output.stdout);
    let leaked: Vec<_> = inherited
        .lines()
        .filter(|line| keys.iter().any(|key| line.starts_with(&format!("{key}="))))
        .collect();
    assert!(leaked.is_empty(), "child inherited {leaked:?}");
}
