use std::process::Command;

#[path = "runtime_root_guard/process_tests.rs"]
mod process_tests;

#[test]
fn guard_keeps_approval_debug_and_children_in_tmp_and_restores_fallback_after_drop() {
    use super::session_hosts::approval_store::{ApprovalStore, FileApprovalStore};

    const CELL: &str = "ADK_GUARDED_RUNTIME_ROOT_PROBE";
    const TEST: &str = "config::runtime_root_tests::guard_keeps_approval_debug_and_children_in_tmp_and_restores_fallback_after_drop";
    match std::env::var(CELL).as_deref() {
        Ok("inherited") => {
            assert_eq!(
                super::runtime_root().unwrap(),
                std::path::PathBuf::from(std::env::var_os("ADK_EXPECT_RUNTIME_ROOT").unwrap())
            );
            return;
        }
        Ok("guarded") => {
            assert!(std::env::var_os("AGENTDESK_ROOT_DIR").is_none());
            let fallback = super::runtime_root().unwrap();
            {
                let _root = super::TestRuntimeRootGuard::new();
                let root = super::runtime_root().unwrap();
                assert_ne!(root, fallback);
                let config: super::Config = serde_json::from_value(serde_json::json!({
                    "server": {}, "cluster": {"instance_id": "test-node"},
                    "agents": [{"id": "fixture", "name": "fixture", "channels": {
                        "claude": {"id": "41", "runtime": "tui"}
                    }}], "session_hosts": {"herdr_core": {
                        "endpoints": {"isolated": {"execution_node": "other-node", "socket_path": root.join("hc.sock")}},
                        "channels": {"41": "isolated"}
                    }}
                })).unwrap();
                let hosts = super::session_hosts::BootSessionHosts::from_config(&config).unwrap();
                let store = FileApprovalStore::runtime(
                    crate::services::discord::runtime_store::atomic_write,
                );
                assert_eq!(
                    store.0.as_ref().unwrap(),
                    &root.join("runtime/session_hosts_approval")
                );
                if crate::services::discord::runtime_store::PARENT_DIR_FSYNC_FLUSHES {
                    store.save(&hosts).unwrap();
                    let snapshot: serde_json::Value = serde_json::from_slice(
                        &std::fs::read(root.join("runtime/session_hosts_approval/current.json"))
                            .unwrap(),
                    )
                    .unwrap();
                    assert_eq!(
                        snapshot["projection"]["hosts"]["herdr_core"]["endpoints"]["isolated"]["socket_path"],
                        root.join("hc.sock").to_str().unwrap()
                    );
                }
                let output = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", TEST, "--nocapture"])
                    .env(CELL, "inherited")
                    .env("ADK_EXPECT_RUNTIME_ROOT", &root)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
            }
            assert_eq!(super::runtime_root(), Some(fallback));
            assert!(std::env::var_os("AGENTDESK_ROOT_DIR").is_none());
            return;
        }
        _ => {}
    }
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(CELL, "guarded")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env_remove("AGENTDESK_ROOT_DIR")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
    assert!(!home.path().join(".adk").exists());
}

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
    let inherited = home.path().join("operating");
    for value in [None, Some(""), Some(" \t "), inherited.to_str()] {
        let temp = tempfile::tempdir().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "config::runtime_root_tests::missing_or_empty_runtime_root_uses_a_stable_process_temporary_root", "--nocapture"])
            .env(CELL, "1")
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("TMPDIR", temp.path())
            .env("TMP", temp.path())
            .env("TEMP", temp.path())
            .env_remove("AGENTDESK_ROOT_DIR");
        if value == inherited.to_str() {
            command
                .env("NEXTEST", "1")
                .env_remove("AGENTDESK_TEST_RUNTIME");
        }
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
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }
    assert!(!inherited.exists());
    assert!(!home.path().join(".adk").exists());
}
