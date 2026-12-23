use super::*;
use serde_json::{Value, json};

fn owned() -> Value {
    json!({"codex_ownership": {
        "execution_nonce": "captured", "proof_seq": 7, "dev": 8, "ino": 9
    }})
}

#[cfg(unix)]
#[test]
fn readonly_marker_probes_never_create_sessions_or_normalize_its_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let tmux = format!("absent-readonly-{}", uuid::Uuid::new_v4());
    let [nonce_path, _] = marker_paths(&tmux, "spawn_nonce").unwrap();
    let sessions = nonce_path.parent().unwrap();
    assert_eq!(sessions, root.path().join("runtime/sessions"));
    assert_eq!(read_nonce(&tmux), SpawnNonceMarker::Absent);
    assert!(runtime_markers_match(&tmux));
    assert!(!crate::services::tui_prompt_dedupe::codex_verified_requires_proof(&tmux));
    assert!(!root.path().join("runtime").exists());

    fs::create_dir_all(sessions).unwrap();
    fs::set_permissions(sessions, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(&nonce_path, "captured").unwrap();
    let before = fs::read(&nonce_path).unwrap();
    assert_eq!(
        read_nonce(&tmux),
        SpawnNonceMarker::Known("captured".into())
    );
    assert!(runtime_markers_match(&tmux));
    assert!(!crate::services::tui_prompt_dedupe::codex_verified_requires_proof(&tmux));
    assert_eq!(fs::read(&nonce_path).unwrap(), before);
    assert_eq!(
        fs::metadata(sessions).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(fs::read_dir(sessions).unwrap().count(), 1);
}
