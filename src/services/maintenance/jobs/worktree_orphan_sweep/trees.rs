use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::services::git::worktree_cleanup::PreservedCounts;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub scanned_dirs: u64,
    pub active_cwd_count: u64,
    pub orphan_count: u64,
    pub removed_dirs: u64,
    pub errors: u64,
    pub managed_scanned: u64,
    pub managed_removed: u64,
    pub protected_unmatched: u64,
    pub protected_fresh: u64,
    pub preserved: PreservedCounts,
}

pub(super) async fn run_blocking_filesystem<T, F>(operation: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        #[cfg(any(test, feature = "test-support"))]
        observe_blocking_call_site();
        operation()
    })
    .await
    .map_err(|error| anyhow::anyhow!("worktree filesystem task failed: {error}"))
}

pub(super) fn child_directories(root: &Path) -> impl Iterator<Item = PathBuf> {
    let entries = std::fs::read_dir(root).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.metadata().is_ok_and(|metadata| metadata.is_dir()))
        .map(|entry| entry.path())
}

#[cfg(any(test, feature = "test-support"))]
pub(super) static BLOCKING_CALL_SITE_OBSERVER: std::sync::Mutex<
    Option<std::sync::mpsc::Sender<std::thread::ThreadId>>,
> = std::sync::Mutex::new(None);

#[cfg(any(test, feature = "test-support"))]
fn observe_blocking_call_site() {
    if let Some(observer) = BLOCKING_CALL_SITE_OBSERVER
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
    {
        let _ = observer.send(std::thread::current().id());
    }
}

fn path_equals_or_nested_under(candidate: &str, dir: &str) -> bool {
    candidate
        .strip_prefix(dir)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

pub(super) fn is_dir_active(dir: &Path, active_cwds: &HashSet<String>) -> bool {
    let dir_str = dir.to_string_lossy();
    active_cwds
        .iter()
        .any(|cwd| path_equals_or_nested_under(cwd, dir_str.as_ref()))
}

pub(crate) fn has_live_host_owner(dir: &Path, live_host_paths: &HashSet<String>) -> bool {
    is_dir_active(dir, live_host_paths)
        || dir
            .canonicalize()
            .is_ok_and(|canonical| is_dir_active(&canonical, live_host_paths))
}

pub(super) fn infer_repo_root_from_worktree(path: &Path) -> Option<PathBuf> {
    let git_file = path.join(".git");
    let contents = std::fs::read_to_string(&git_file).ok()?;
    let gitdir = contents
        .lines()
        .find_map(|line| line.strip_prefix("gitdir: "))
        .map(str::trim)?;
    let gitdir = path.join(gitdir).canonicalize().ok()?;
    let worktrees = gitdir.parent()?;
    let repo_dot_git = worktrees.parent()?;
    if worktrees.file_name()? != "worktrees" || repo_dot_git.file_name()? != ".git" {
        return None;
    }
    repo_dot_git.parent().map(Path::to_path_buf)
}
