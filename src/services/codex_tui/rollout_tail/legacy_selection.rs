//! Legacy discovery keeps its cwd, UUID and newest-mtime ordering.

use super::*;

pub(super) fn wait_for_rollout(
    sessions_dir: &Path,
    cancel: Option<&CancelToken>,
    alive: impl FnMut() -> bool,
    timeout: Duration,
    find: impl FnMut() -> Option<PathBuf>,
    resumed: bool,
) -> Result<PathBuf, String> {
    use crate::services::tui_input::poll::{WaitStop, wait_for_source};
    let label = if resumed {
        "resumed rollout"
    } else {
        "rollout"
    };
    wait_for_source(
        || cancel_requested(cancel),
        find,
        alive,
        |elapsed| elapsed > timeout,
        Duration::from_millis(100),
        std::convert::identity,
    )
    .map_err(|stop| match stop {
        WaitStop::Cancelled => format!("cancelled waiting for Codex {label} transcript"),
        WaitStop::Exited if resumed => {
            "Codex TUI exited before updating a resumed rollout transcript".into()
        }
        WaitStop::Exited => "Codex TUI exited before creating a rollout transcript".into(),
        WaitStop::TimedOut => format!(
            "Timeout waiting for Codex {label} transcript under {}",
            sessions_dir.display()
        ),
    })
}
pub fn latest_rollout_for_cwd_since(
    cwd: &Path,
    modified_since: SystemTime,
    sessions_dir: &Path,
) -> Option<PathBuf> {
    rollout_candidates_for_cwd_since(cwd, modified_since, sessions_dir)
        .into_iter()
        .next()
}

pub fn latest_unclaimed_rollout_for_cwd_since(
    cwd: &Path,
    modified_since: SystemTime,
    sessions_dir: &Path,
    claimed_rollout_paths: &HashSet<PathBuf>,
) -> Option<PathBuf> {
    rollout_candidates_for_cwd_since(cwd, modified_since, sessions_dir)
        .into_iter()
        .find(|path| !rollout_path_is_claimed(path, claimed_rollout_paths))
}

pub fn rollout_candidates_for_cwd_since(
    cwd: &Path,
    modified_since: SystemTime,
    sessions_dir: &Path,
) -> Vec<PathBuf> {
    let canonical_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
    for item in super::super::rollout_index::cached_indexed_rollouts(sessions_dir) {
        if item.modified < modified_since {
            continue;
        }
        let Some(meta) = item.meta.as_ref() else {
            continue;
        };
        if meta.is_subagent() {
            continue;
        }
        let session_cwd =
            std::fs::canonicalize(&meta.cwd).unwrap_or_else(|_| PathBuf::from(&meta.cwd));
        if session_cwd != canonical_cwd {
            continue;
        }
        candidates.push((item.modified, item.path));
    }
    candidates.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    candidates.into_iter().map(|(_, path)| path).collect()
}

fn rollout_path_is_claimed(path: &Path, claimed_rollout_paths: &HashSet<PathBuf>) -> bool {
    if claimed_rollout_paths.contains(path) {
        return true;
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    claimed_rollout_paths.contains(&canonical)
}
