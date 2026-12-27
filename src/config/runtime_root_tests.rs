use std::process::Command;

#[path = "runtime_root_guard/process_tests.rs"]
mod process_tests;

#[test]
fn missing_or_empty_runtime_root_uses_a_stable_process_temporary_root() {
    const CELL: &str = "ADK_RUNTIME_ROOT_PROBE";
    if std::env::var_os(CELL).is_some() {
        let _lock = super::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let _marker =
            super::TestEnvVarGuard::capture_after_shared_test_env_lock("AGENTDESK_TEST_RUNTIME");
        // SAFETY: this isolated child holds the shared environment lock.
        unsafe { std::env::remove_var("AGENTDESK_TEST_RUNTIME") };
        let before = std::env::var_os("AGENTDESK_ROOT_DIR");
        let result = std::panic::catch_unwind(super::runtime_root);
        let root = result.expect("missing test ROOT must not panic").unwrap();
        assert!(root.starts_with(std::env::temp_dir()));
        assert!(!root.starts_with(
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join(".adk/release")
        ));
        assert_eq!(super::runtime_root(), Some(root.clone()));
        let threaded = std::thread::spawn(super::runtime_root).join().unwrap();
        assert_eq!(threaded, Some(root));
        assert_eq!(std::env::var_os("AGENTDESK_ROOT_DIR"), before);
        return;
    }
    let home = tempfile::tempdir().unwrap();
    for value in [None, Some(""), Some(" \t ")] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "config::runtime_root_tests::missing_or_empty_runtime_root_uses_a_stable_process_temporary_root", "--nocapture"])
            .env(CELL, "1")
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env_remove("AGENTDESK_ROOT_DIR");
        if let Some(value) = value {
            command.env("AGENTDESK_ROOT_DIR", value);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "override={value:?}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
    }
    assert!(!home.path().join(".adk").exists());
}
