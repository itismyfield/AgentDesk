//! Newest runtime-activity mtime of a tmux session's relay and provider files.
use crate::services::session_host::{CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT, resolve_session_temp_path};

/// #3053: most-recent runtime activity instant for a tmux session, as a
/// unix-epoch nanosecond count. Considers the relay output (`jsonl`) file mtime,
/// the `.generation` marker mtime, and (best-effort) the provider transcript
/// mtime. These files are touched by the live wrapper/relay even when the
/// session-key heartbeat path silently misses the idle-kill row, so they are a
/// reliable "is this tmux actually doing work?" signal at kill time. Returns 0
/// when nothing is observable.
///
/// #3169: also reused by the stall-watchdog (`recovery.rs`) as a liveness probe
/// before it force-cleans a `desynced` channel — a self-paced loop session that
/// is mid-write touches its jsonl even while the inflight row reads stale, so a
/// fresh probe here means the "desync" is a loop mid-write, not a hang.
pub fn latest_runtime_activity_unix_nanos(tmux_session_name: &str) -> i64 {
    fn mtime_nanos(path: &str) -> i64 {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_nanos()).ok())
            .unwrap_or(0)
    }

    let mut latest = 0i64;

    // Relay output (jsonl) — written by the live wrapper on every provider event.
    if let Some(output_path) = resolve_session_temp_path(tmux_session_name, "jsonl") {
        latest = latest.max(mtime_nanos(&output_path));
    }
    // `.generation` marker — written once per spawn; covers fresh sessions whose
    // jsonl has not yet been created.
    if let Some(generation_path) = resolve_session_temp_path(tmux_session_name, "generation") {
        latest = latest.max(mtime_nanos(&generation_path));
    }
    // Codex TUI direct mode writes provider-native rollout JSONL under
    // ~/.codex/sessions/... and only stores that path in a small AgentDesk
    // marker. Use the marker and the rollout file as liveness anchors; the
    // AgentDesk relay jsonl may remain quiet while Codex keeps appending output.
    if let Some(marker_path) =
        resolve_session_temp_path(tmux_session_name, CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT)
    {
        latest = latest.max(mtime_nanos(&marker_path));
    }
    if let Some(marker) =
        crate::services::codex_tui::session::read_codex_tui_rollout_marker(tmux_session_name)
    {
        latest = latest.max(marker.rollout_path.to_str().map(mtime_nanos).unwrap_or(0));
    }
    // Claude TUI direct mode relays from the provider-native transcript under
    // ~/.claude/projects. Treat the bound transcript mtime as runtime activity
    // so manual recovery does not keep a stale wrapper jsonl while Claude is
    // actively appending to the real transcript.
    if let Some(binding) =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(tmux_session_name)
        && binding.runtime_kind == crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui
    {
        latest = latest.max(mtime_nanos(&binding.output_path));
    }

    latest
}

#[cfg(test)]
mod tests {
    use super::latest_runtime_activity_unix_nanos;

    fn mtime_nanos(path: &std::path::Path) -> i64 {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
            .unwrap_or(0)
    }

    #[test]
    fn latest_runtime_activity_uses_codex_tui_rollout_marker_target() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let tmux = format!("AgentDesk-codex-runtime-{}", uuid::Uuid::new_v4());
        let dir = tempfile::tempdir().expect("tempdir");
        let rollout = dir.path().join("rollout.jsonl");
        std::fs::write(&rollout, "{\"type\":\"session_meta\"}\n").expect("write rollout");
        crate::services::codex_tui::session::write_codex_tui_rollout_marker(
            &tmux,
            &rollout,
            Some("session-runtime-activity"),
        )
        .expect("write marker");
        let marker = std::path::PathBuf::from(crate::services::session_host::session_temp_path(
            &tmux,
            crate::services::session_host::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
        ));
        let old = filetime::FileTime::from_unix_time(1_700_000_000, 0);
        let new = filetime::FileTime::from_unix_time(1_700_000_600, 0);
        filetime::set_file_mtime(&marker, old).expect("set marker mtime");
        filetime::set_file_mtime(&rollout, new).expect("set rollout mtime");

        let latest = latest_runtime_activity_unix_nanos(&tmux);

        assert_eq!(latest, mtime_nanos(&rollout));
        assert!(latest > mtime_nanos(&marker));
        let _ = std::fs::remove_file(marker);
    }

    #[test]
    fn latest_runtime_activity_uses_claude_tui_bound_transcript() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _dedupe_guard = crate::services::tui_prompt_dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let tmux = format!("AgentDesk-claude-runtime-{}", uuid::Uuid::new_v4());
        let dir = tempfile::tempdir().expect("tempdir");
        let transcript = dir.path().join("claude-transcript.jsonl");
        std::fs::write(&transcript, "{\"type\":\"assistant\"}\n").expect("write transcript");
        let transcript_time = filetime::FileTime::from_unix_time(1_700_001_000, 0);
        filetime::set_file_mtime(&transcript, transcript_time).expect("set transcript mtime");
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            &tmux,
            crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                output_path: transcript.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(uuid::Uuid::new_v4().to_string()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );

        let latest = latest_runtime_activity_unix_nanos(&tmux);

        assert_eq!(latest, mtime_nanos(&transcript));
        assert!(crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&tmux));
    }
}
