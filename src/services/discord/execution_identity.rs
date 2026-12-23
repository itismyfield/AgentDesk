use crate::services::session_host::resolve_session_temp_path;
use crate::services::tmux_common::spawn_markers::SPAWN_NONCE_SUFFIX;

pub(in crate::services::discord) fn read_spawn_nonce(tmux_session_name: &str) -> Option<String> {
    let path = resolve_session_temp_path(tmux_session_name, SPAWN_NONCE_SUFFIX)?;
    let raw = std::fs::read_to_string(&path).ok()?;
    let nonce = raw.trim();
    if nonce.is_empty() {
        return None;
    }
    Some(nonce.to_string())
}

// Herdr executions compare the stored hosted record, not a `.spawn_nonce` marker.
#[path = "execution_identity/herdr_observation.rs"]
pub(crate) mod herdr_observation;

#[cfg(test)]
mod tests {
    use super::*;

    fn isolated_runtime_root() -> (tempfile::TempDir, crate::config::TestEnvVarGuard) {
        let root = tempfile::tempdir().expect("isolated runtime root");
        let env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
        (root, env)
    }

    fn unique_session(label: &str) -> String {
        format!("AgentDesk-5071-{label}-{}", uuid::Uuid::new_v4().simple())
    }

    #[cfg(unix)]
    #[test]
    fn readonly_marker_probes_never_create_sessions_or_normalize_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (root, _env) = isolated_runtime_root();
        let name = unique_session("readonly-source");
        let marker = std::path::PathBuf::from(
            crate::services::session_host::session_temp_path_read_only(&name, SPAWN_NONCE_SUFFIX),
        );
        let sessions = marker.parent().unwrap();
        assert_eq!(read_spawn_nonce(&name), None);
        assert!(!crate::services::tui_prompt_dedupe::codex_verified_requires_proof(&name));
        assert!(!root.path().join("runtime").exists());
        std::fs::create_dir_all(sessions).unwrap();
        std::fs::set_permissions(sessions, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&marker, b"captured\n").unwrap();
        assert_eq!(read_spawn_nonce(&name).as_deref(), Some("captured"));
        assert!(!crate::services::tui_prompt_dedupe::codex_verified_requires_proof(&name));
        assert_eq!(std::fs::read(&marker).unwrap(), b"captured\n");
        assert_eq!(
            std::fs::metadata(sessions).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(std::fs::read_dir(sessions).unwrap().count(), 1);
    }
}
