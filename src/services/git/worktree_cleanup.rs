use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use super::GitCommand;
mod cwd;

pub(crate) enum Removal<'a> {
    Git(&'a Path, bool, Option<&'a str>),
    Plain,
    Prune,
}

pub(crate) type Preservation = &'static str;
pub(crate) type RemovalResult = Result<(), Preservation>;
pub(crate) type PreservedCounts = BTreeMap<Preservation, u64>;

pub(crate) fn log_preserved(path: &Path, reason: Preservation) {
    tracing::info!(path = %path.display(), reason, "worktree preserved");
}

pub(crate) fn record_preserved(counts: &mut PreservedCounts, path: &Path, reason: Preservation) {
    log_preserved(path, reason);
    *counts.entry(reason).or_default() += 1;
}

pub(crate) fn cleanup(path: &Path, removal: Removal<'_>) -> RemovalResult {
    let result = (|| {
        if matches!(removal, Removal::Prune) {
            return GitCommand::new()
                .repo(path)
                .args(["worktree", "prune"])
                .run_output()
                .map(|_| "pruned_metadata")
                .map_err(|_| "prune_failed");
        }
        let target = path.canonicalize().map_err(|_| "path_unavailable")?;
        let command = if let Removal::Git(repo, force, dropping_branch) = removal {
            let refs = GitCommand::new()
                .repo(&target)
                .args(["for-each-ref", "--contains=HEAD", "--format=%(refname)"])
                .run_text()
                .map_err(|_| "ref_query_failed")?;
            if !refs.lines().any(|name| {
                dropping_branch
                    .is_none_or(|branch| name.strip_prefix("refs/heads/") != Some(branch))
            }) {
                return Err("unreachable_head");
            }
            let mut command = GitCommand::new().repo(repo).args(["worktree", "remove"]);
            if force {
                command = command.arg("--force");
            }
            Some(command.arg("--").arg(&target))
        } else {
            if !matches!(target.join(".git").symlink_metadata(), Err(error) if error.kind() == ErrorKind::NotFound)
            {
                return Err("git_pointer_present_or_unreadable");
            }
            None
        };
        if cwd::has_live_cwd(&target).map_err(|_| "cwd_query_failed")? {
            return Err("live_cwd");
        }
        if let Some(command) = command {
            command.run_output().map_err(|_| "git_remove_failed")?;
        } else {
            std::fs::remove_dir_all(path).map_err(|_| "plain_remove_failed")?;
        }
        Ok("removed_unowned")
    })();
    match result {
        Ok(reason) => tracing::info!(path = %path.display(), reason, "worktree cleanup completed"),
        Err(reason) => log_preserved(path, reason),
    }
    result.map(|_| ())
}
