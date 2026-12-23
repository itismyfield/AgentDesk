//! Rollout discovery, session metadata matching, and path identity.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The Codex home this host reads rollouts under, honouring the `CODEX_HOME`
/// override. Split out of `default_codex_sessions_dir` for #5452 PR-A so
/// `tmux_common::classify_watcher_jsonl_owner` recognises a provider-owned file
/// anywhere under the home rather than only under `sessions/` — Codex keeps
/// other state there too, and none of it is AgentDesk's to rewrite.
pub fn default_codex_home() -> Option<PathBuf> {
    crate::config::test_instance::environment::default_provider_home(
        "codex",
        std::env::var_os("CODEX_HOME"),
    )
}

pub fn default_codex_sessions_dir() -> Option<PathBuf> {
    default_codex_home().map(|home| home.join("sessions"))
}

pub fn observe_rollout_turn_state(
    rollout_path: &Path,
) -> crate::services::tui_turn_state::TuiTurnState {
    crate::services::tui_turn_state::observe_codex_jsonl_turn_state(rollout_path)
}

/// Find a codex rollout transcript by its session UUID alone, scanning the
/// configured codex sessions directory. Used by recovery / restore paths after
/// a dcserver restart: the inflight row carries `session_id` but its stored
/// `output_path` may point at the AgentDesk-side relay JSONL that does not
/// exist for codex_tui (codex writes directly to `~/.codex/sessions/...`).
/// Returns the first matching `rollout-*-<session_id>.jsonl` whose filename
/// ends with the session UUID — codex assigns one rollout per session id.
pub fn find_rollout_by_session_id(session_id: &str) -> Option<PathBuf> {
    let sessions_dir = default_codex_sessions_dir()?;
    find_rollout_by_session_id_under(&sessions_dir, session_id)
}

pub fn find_rollout_by_session_id_under(sessions_dir: &Path, session_id: &str) -> Option<PathBuf> {
    if !test_sessions_directory_admitted(sessions_dir) {
        return None;
    }
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let suffix = format!("-{trimmed}.jsonl");
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for path in scoped_rollout_files(sessions_dir) {
        let matches = path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|name| name.ends_with(&suffix));
        if !matches {
            continue;
        }
        let modified = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if best
            .as_ref()
            .is_none_or(|(best_modified, _)| modified >= *best_modified)
        {
            best = Some((modified, path));
        }
    }
    best.map(|(_, path)| path)
}

fn scoped_rollout_files(root: &Path) -> Vec<PathBuf> {
    let scoped = crate::config::test_instance::requested();
    crate::services::codex_tui::rollout_index::rollout_files_matching(root, |path| {
        !scoped || crate::config::test_instance::environment::validate_path(path).is_ok()
    })
}
fn test_sessions_directory_admitted(sessions_dir: &Path) -> bool {
    !crate::config::test_instance::requested()
        || crate::config::test_instance::environment::provider_home("codex")
            .is_ok_and(|home| home.is_some_and(|home| sessions_dir == home.join("sessions")))
}
