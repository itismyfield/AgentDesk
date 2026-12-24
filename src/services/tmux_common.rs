pub mod runtime_activity;
pub mod runtime_hint_fence;
mod session_markers;
#[cfg(unix)]
pub mod spawn_markers;
#[cfg(any(test, feature = "test-support"))]
pub use session_markers::write_tmux_runtime_kind_marker;
pub use session_markers::{
    AuthMarkers, advance_claude_session_auth, claude_session_auth,
    resolve_tmux_runtime_kind_marker, tmux_session_auth_profile_matches,
};
#[cfg(unix)]
pub use session_markers::{
    claude_session_auth_matches, write_claude_session_auth,
    write_tmux_runtime_kind_marker_under_fence,
};

use std::fs::File;
use std::path::Path;

use crate::services::session_host::{
    CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT, TmuxSourceAuthority, legacy_tmp_session_path,
    session_temp_path, with_tmux_source_authority,
};

pub const CLAUDE_TUI_HOOK_SETTINGS_TEMP_EXT: &str = "claude-tui-settings.json";
pub const CORE_OPENING_TEMP_EXT: &str = "core_opening";
pub const CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT: &str = "claude-tui.sh";
pub(crate) const CODEX_TUI_HOME_TEMP_EXT: &str = "codex-tui-home";
pub const TMUX_RUNTIME_KIND_TEMP_EXT: &str = "runtime-kind";
pub(crate) const TMUX_CHANNEL_TEMP_EXT: &str = "channel";

const TMUX_AUTH_PROFILE_TEMP_EXT: &str = "auth_profile";
const CLAUDE_SESSION_AUTH_TEMP_EXT: &str = "auth_session";

/// Delete all known session temp files for the given tmux session.
/// Idempotent — missing files are not errors. Hits both the new persistent
/// location and the legacy `/tmp/` location so cleanup is total regardless
/// of where the wrapper originally wrote.
pub fn cleanup_session_temp_files(session_name: &str) {
    #[cfg(unix)]
    let result = runtime_hint_fence::RuntimeHintFence::acquire(session_name)
        .and_then(|fence| cleanup_session_temp_files_under_fence(&fence, session_name));
    #[cfg(not(unix))]
    let result = with_tmux_source_authority(session_name, |authority| {
        cleanup_session_temp_files_under_source_authority(authority, session_name)
    });
    if let Err(error) = result {
        tracing::warn!(session_name, %error, "session temp cleanup fence refused");
    }
}

#[cfg(unix)]
pub fn cleanup_session_temp_files_under_fence(
    fence: &runtime_hint_fence::RuntimeHintFence,
    session_name: &str,
) -> Result<(), String> {
    fence.validate(session_name)?;
    with_tmux_source_authority(session_name, |authority| {
        cleanup_session_temp_files_under_source_authority(authority, session_name, fence)
    })
}

pub fn cleanup_session_temp_files_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    session_name: &str,
    #[cfg(unix)] fence: &runtime_hint_fence::RuntimeHintFence,
) -> Result<(), String> {
    #[cfg(unix)]
    fence.validate(session_name)?;
    if authority.session() != session_name {
        return Err("runtime hint cleanup source differs".into());
    }
    // All extensions we ever allocate under the session prefix.
    const EXTS: &[&str] = &[
        "jsonl",
        "input",
        "prompt",
        "owner",
        "sh",
        "generation",
        TMUX_AUTH_PROFILE_TEMP_EXT,
        CLAUDE_SESSION_AUTH_TEMP_EXT,
        // Remove the old spawn nonce so a failed respawn cannot inherit its instance key.
        "spawn_nonce",
        "exit_reason",
        TMUX_RUNTIME_KIND_TEMP_EXT,
        TMUX_CHANNEL_TEMP_EXT,
        CLAUDE_TUI_HOOK_SETTINGS_TEMP_EXT,
        CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT,
        CORE_OPENING_TEMP_EXT,
        CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
    ];
    if EXTS.iter().chain([&CODEX_TUI_HOME_TEMP_EXT]).any(|ext| {
        std::fs::symlink_metadata(session_temp_path(session_name, ext)).is_ok()
            || std::fs::symlink_metadata(legacy_tmp_session_path(session_name, ext)).is_ok()
    }) {
        authority.invalidate();
    }
    for ext in EXTS {
        let _ = std::fs::remove_file(session_temp_path(session_name, ext));
        let _ = std::fs::remove_file(legacy_tmp_session_path(session_name, ext));
    }
    let _ = std::fs::remove_dir_all(session_temp_path(session_name, CODEX_TUI_HOME_TEMP_EXT));
    let _ = std::fs::remove_dir_all(legacy_tmp_session_path(
        session_name,
        CODEX_TUI_HOME_TEMP_EXT,
    ));
    Ok(())
}

/// Path to the owner marker file for a tmux session.
pub fn tmux_owner_path(tmux_session_name: &str) -> String {
    session_temp_path(tmux_session_name, "owner")
}

/// Path to the durable Discord channel binding for a tmux session.
pub fn tmux_channel_path(tmux_session_name: &str) -> String {
    session_temp_path(tmux_session_name, TMUX_CHANNEL_TEMP_EXT)
}

/// Persist the Discord channel owning a tmux session across dcserver restarts.
#[cfg(any(test, feature = "test-support"))]
pub fn write_tmux_channel_binding(tmux_session_name: &str, channel_id: u64) -> Result<(), String> {
    with_tmux_source_authority(tmux_session_name, |authority| {
        write_tmux_channel_binding_with_name(authority, tmux_session_name, channel_id)
    })
}

pub(crate) fn write_tmux_channel_binding_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    channel_id: u64,
) -> Result<(), String> {
    write_tmux_channel_binding_with_name(authority, authority.session(), channel_id)
}

fn write_tmux_channel_binding_with_name(
    authority: &TmuxSourceAuthority<'_>,
    tmux_session_name: &str,
    channel_id: u64,
) -> Result<(), String> {
    if channel_id == 0 {
        return Err("tmux channel binding requires a non-zero channel id".to_string());
    }
    let path = std::path::PathBuf::from(tmux_channel_path(tmux_session_name));
    let temp_path = path.with_extension("channel.tmp");
    let changed = read_tmux_channel_binding(tmux_session_name) != Some(channel_id);
    std::fs::write(&temp_path, channel_id.to_string())
        .and_then(|_| {
            if changed {
                authority.invalidate();
            }
            std::fs::rename(&temp_path, &path)
        })
        .map_err(|e| format!("Failed to write tmux channel binding: {e}"))
}

/// Read a durable Discord channel binding for a surviving tmux session.
pub fn read_tmux_channel_binding(tmux_session_name: &str) -> Option<u64> {
    std::fs::read_to_string(tmux_channel_path(tmux_session_name))
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|value: &u64| *value != 0)
}

#[cfg(unix)]
pub(crate) fn rotation_target_was_swapped(file: &File, path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let opened = file.metadata()?;
    match std::fs::symlink_metadata(path) {
        Ok(entry) => Ok(entry.dev() != opened.dev() || entry.ino() != opened.ino()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

#[cfg(not(unix))]
pub(crate) fn rotation_target_was_swapped(_file: &File, _path: &Path) -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod channel_binding_tests {
    use super::*;

    #[test]
    fn channel_binding_round_trips_for_restart_recovery() {
        // `set_agentdesk_root_for_test` holds `shared_test_env_lock` for the
        // lifetime of the guard and restores `AGENTDESK_ROOT_DIR` on drop, so
        // `runtime_root` stays fixed between the write and the read below. The
        // held lock is what fixes this test, not the tempdir alone: a sibling
        // that swaps the ambient root is what used to delete the path out from
        // under it. Do not narrow this to a variant that skips the lock.
        let runtime_root = tempfile::tempdir().expect("tempdir");
        let _root_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());

        let session = "AgentDesk-claude-dm-4145-test";
        cleanup_session_temp_files(session);
        write_tmux_channel_binding(session, 1_479_235_289_540_000_000).unwrap();
        assert_eq!(
            read_tmux_channel_binding(session),
            Some(1_479_235_289_540_000_000)
        );
        cleanup_session_temp_files(session);
        assert_eq!(read_tmux_channel_binding(session), None);
    }
}

#[cfg(test)]
mod sentinel_tests {
    use super::*;
    use crate::services::session_host;

    #[cfg(unix)]
    #[test]
    fn agentdesk_temp_dir_ensures_sessions_dir_once_per_runtime_root() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mode = |dir: &Path| std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        let first_root = tempfile::tempdir().expect("first root");
        let second_root = tempfile::tempdir().expect("second root");

        {
            let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                first_root.path(),
            );
            let dir = std::path::PathBuf::from(session_host::agentdesk_temp_dir());
            assert_eq!(dir, first_root.path().join("runtime/sessions"));
            assert_eq!(mode(&dir), 0o700);

            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            for _ in 0..8 {
                let _ = session_temp_path("issue-8385-sess", "jsonl");
                let _ = session_host::agentdesk_temp_dir();
            }
            assert_eq!(
                mode(&dir),
                0o755,
                "repeat path builds for the same runtime root must not redo the sessions dir ensure"
            );
        }

        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            second_root.path(),
        );
        let dir = std::path::PathBuf::from(session_host::agentdesk_temp_dir());
        assert_eq!(dir, second_root.path().join("runtime/sessions"));
        assert_eq!(mode(&dir), 0o700, "a new runtime root must be ensured");

        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(second_root.path()).unwrap().uid() == 0 {
            return;
        }
        let failing_root = tempfile::tempdir().expect("failing root");
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            failing_root.path(),
        );
        let dir = failing_root.path().join("runtime/sessions");
        std::fs::create_dir(failing_root.path().join("runtime")).unwrap();
        std::os::unix::fs::symlink("/", &dir).unwrap();
        let _ = session_host::agentdesk_temp_dir();
        std::fs::remove_file(&dir).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = session_host::agentdesk_temp_dir();
        assert_eq!(
            mode(&dir),
            0o700,
            "a sessions dir whose permission setup failed must not count as ensured"
        );
    }
}
