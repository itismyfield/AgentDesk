use super::*;
use crate::config::TestEnvVarGuard as Guard;
use std::os::unix::fs::PermissionsExt;

const TRUST: &str =
    "Do you trust this folder?\n› 1. Yes, proceed\n  2. No, exit\nPress enter to continue";

fn fixture() -> (tempfile::TempDir, Vec<Guard>) {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("home/sessions")).unwrap();
    let tmux = root.path().join("tmux");
    std::fs::write(
        &tmux,
        "#!/bin/sh\ncase \"$*\" in *capture-pane*) cat \"$I8165_PANE\";; *) exit 64;; esac\n",
    )
    .unwrap();
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
    let guards = vec![
        Guard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root.path()),
        Guard::prepend_path_after_shared_test_env_lock(root.path()),
        Guard::set_path_after_shared_test_env_lock("CODEX_HOME", &root.path().join("home")),
        Guard::set_path_after_shared_test_env_lock("I8165_PANE", &root.path().join("pane")),
    ];
    (root, guards)
}

fn wait(
    root: &Path,
    resumed: bool,
    cancel: Option<Arc<CancelToken>>,
) -> Result<CodexTuiTailResult, String> {
    let (tx, _rx) = std::sync::mpsc::channel();
    let options = RolloutTailOptions {
        wait_for_rollout: Duration::from_secs(2),
        tmux_session_name: Some("test-i8165-startup".into()),
        ..Default::default()
    };
    if resumed {
        tail_resumed_rollout_for_session_with_handoff_options(
            root,
            "session",
            &root.join("old.jsonl"),
            0,
            SystemTime::UNIX_EPOCH,
            &root.join("home/sessions"),
            tx,
            cancel,
            || true,
            options,
        )
    } else {
        tail_latest_rollout_for_cwd_with_handoff_options(
            root,
            SystemTime::UNIX_EPOCH,
            tx,
            cancel,
            || true,
            options,
        )
    }
}

#[test]
fn startup_dialog_fails_fresh_and_resumed_with_reason_and_cwd() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (root, _guards) = fixture();
    for (pane, reason) in [
        (TRUST.to_string(), "trust"),
        ("Trust this folder? Codex can read, edit, and run files here.\n› 1. Trust and continue\n  2. Quit\nenter continue · esc quit".into(), "trust"),
        ("Welcome to Codex\n› 1. Sign in with ChatGPT\n  2. Use an API key\nPress Enter to continue".into(), "sign-in"),
        ("Update available\n› 1. Update now (runs npm install)\n  2. Skip until next version\nPress enter to continue".into(), "update"),
        (TRUST.replace("›", "\x1b[32m›\x1b[0m"), "trust"),
    ] {
        std::fs::write(root.path().join("pane"), pane).unwrap();
        for resumed in [false, true] {
            let error = wait(root.path(), resumed, None).unwrap_err();
            assert!(error.contains(reason) && error.contains(root.path().to_str().unwrap()), "{error}");
            assert!(!error.contains("Timeout"), "{error}");
        }
    }
}

#[test]
fn startup_dialog_does_not_override_an_available_rollout() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (root, _guards) = fixture();
    std::fs::write(root.path().join("pane"), TRUST).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let metadata = serde_json::json!({"type":"session_meta", "payload":{"id":id,"cwd":root.path(),"source":"cli"}});
    let body = concat!(
        r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hello"}]}}"#,
        "\n",
        r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"hello"}}"#,
        "\n",
    );
    std::fs::write(
        root.path()
            .join("home/sessions")
            .join(format!("rollout-{id}.jsonl")),
        format!("{metadata}\n{body}"),
    )
    .unwrap();
    let result = wait(root.path(), false, None).unwrap();
    assert!(matches!(
        result.read_result,
        ReadOutputResult::Completed { .. }
    ));
}
