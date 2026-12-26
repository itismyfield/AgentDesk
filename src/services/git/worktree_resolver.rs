use super::worktree_cleanup::{Removal, RemovalRefusal, cleanup as remove_worktree, log_preserved};
use super::{git_command, git_stdout_trimmed, upstream_base_ref};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct ManagedWorktreeCleanup {
    pub removed: usize,
    pub skipped_dirty: usize,
    pub skipped_unmerged: usize,
    pub skipped_unmanaged: usize,
    pub failed: usize,
    pub preserved: Option<RemovalRefusal>,
}

fn sanitize_path_segment(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "repo".to_string()
    } else {
        trimmed.to_string()
    }
}

fn managed_worktrees_root(repo_dir: &str) -> Option<PathBuf> {
    let repo_name = Path::new(repo_dir)
        .file_name()
        .and_then(|name| name.to_str())
        .map(sanitize_path_segment)
        .unwrap_or_else(|| "repo".to_string());
    crate::config::runtime_root().map(|root| root.join("worktrees").join(repo_name))
}

fn is_managed_worktree_path(repo_dir: &str, worktree_path: &str) -> bool {
    let Some(root) = managed_worktrees_root(repo_dir) else {
        return false;
    };
    let canonical_root = std::fs::canonicalize(root).ok();
    let canonical_path = std::fs::canonicalize(worktree_path).ok();
    match (canonical_root, canonical_path) {
        (Some(root), Some(path)) => path.starts_with(root),
        _ => false,
    }
}

fn worktree_head_is_merged_to_mainline(repo_dir: &str, worktree_path: &str) -> Option<bool> {
    let head = git_stdout_trimmed(worktree_path, &["rev-parse", "HEAD"])
        .filter(|head| !head.is_empty())?;
    let base_ref = upstream_base_ref(repo_dir);
    let status = git_command()
        .args(["merge-base", "--is-ancestor", &head, &base_ref])
        .current_dir(repo_dir)
        .status()
        .ok()?;
    Some(status.success())
}

pub fn cleanup_managed_worktree(repo_dir: &str, worktree_path: &str) -> ManagedWorktreeCleanup {
    let mut cleanup = ManagedWorktreeCleanup::default();
    let path = Path::new(worktree_path);
    if !is_managed_worktree_path(repo_dir, worktree_path) || !path.exists() {
        cleanup.skipped_unmanaged += 1;
        cleanup.preserved = Some("unmanaged_or_missing".into());
    } else if git_stdout_trimmed(worktree_path, &["status", "--porcelain"])
        .is_none_or(|status| !status.is_empty())
    {
        cleanup.skipped_dirty += 1;
        cleanup.preserved = Some("dirty_or_status_failed".into());
    } else if worktree_head_is_merged_to_mainline(repo_dir, worktree_path) != Some(true) {
        cleanup.skipped_unmerged += 1;
        cleanup.preserved = Some("unmerged_or_merge_check_failed".into());
    }
    if let Some(refusal) = cleanup.preserved {
        log_preserved(path, refusal.reason);
        return cleanup;
    }
    let repo = Path::new(repo_dir);
    match remove_worktree(path, Removal::Git(repo, false, None)) {
        Ok(()) => {
            let _ = remove_worktree(repo, Removal::Prune);
            cleanup.removed += 1;
        }
        Err(refusal) => {
            cleanup.preserved = Some(refusal);
            cleanup.failed += usize::from(refusal.failed);
        }
    }
    cleanup
}
