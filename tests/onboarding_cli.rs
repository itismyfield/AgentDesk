#![cfg(unix)]

#[path = "../src/config/runtime_root_guard/test_process.rs"]
mod test_runtime_process;

use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

#[test]
fn onboarding_private_input_resumes_without_echoing_secrets_or_touching_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let secret = format!("synthetic-{}", uuid::Uuid::new_v4());
    let run = |args: &[&str], input: &str, code| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_agentdesk"))
            .arg("onboarding")
            .args(args)
            .env_clear()
            .env("HOME", root)
            .env("AGENTDESK_ROOT_DIR", root)
            .env("AGENTDESK_TEST_RUNTIME", "1")
            .env("PATH", root)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        for bytes in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains(&secret));
        }
        assert_eq!(output.status.code(), Some(code));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let stdin = ["--input", "-"];
    assert_eq!(run(&[], "", 3)["stage"], "none");
    assert_eq!(run(&["--token", &secret], "", 2)["state"], "invalid_input");
    for bad in ["", &format!("{{{secret}"), "[]"] {
        assert_eq!(run(&stdin, bad, 2)["field"], "input");
    }
    let file = ["--input", "private.json"];
    assert_eq!(run(&file, "", 2)["field"], "input");
    let payload=json!({"draft":{"agents":[{"id":"assistant","prompt":"Help"}],"provider_bots":[{"provider":"codex","token":secret}],"notify_token":secret},"database":{"password":secret}}).to_string();
    let path = root.join("private.json");
    fs::write(&path, &payload).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(run(&file, "", 2)["field"], "input");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(run(&file, "", 2)["field"], "command_token");
    let draft = root.join("config/onboarding_draft.json");
    let stored = fs::read_to_string(&draft).unwrap();
    assert!(!stored.contains(&secret));
    let resumed = run(&[], "", 3);
    assert_eq!(resumed["stage"], "checking");
    assert!(
        !resumed["required"]
            .as_array()
            .unwrap()
            .contains(&json!("agents"))
    );
    assert!(
        resumed["required"]
            .as_array()
            .unwrap()
            .contains(&json!("provider_bots"))
    );
    assert_eq!(
        run(
            &stdin,
            &json!({"draft":{"owner_id":secret},"apply":true}).to_string(),
            2
        )["field"],
        "owner_id"
    );
    assert_eq!(fs::read_to_string(&draft).unwrap(), stored);
    assert_eq!(run(&stdin, &payload, 2)["field"], "command_token");
    assert!(!root.join("config/agentdesk.yaml").exists());
}
