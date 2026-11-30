use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use super::GitCommand;
mod cwd;

pub enum Removal<'a> {
    Git(&'a Path, bool, Option<&'a str>),
    Plain,
    Prune,
}

pub type Preservation = &'static str;
pub type RemovalResult = Result<(), Preservation>;
pub type PreservedCounts = BTreeMap<Preservation, u64>;

pub fn log_preserved(path: &Path, reason: Preservation) {
    tracing::info!(path = %path.display(), reason, "worktree preserved");
}

pub fn record_preserved(counts: &mut PreservedCounts, path: &Path, reason: Preservation) {
    log_preserved(path, reason);
    *counts.entry(reason).or_default() += 1;
}

pub fn cleanup(path: &Path, removal: Removal<'_>) -> RemovalResult {
    let result = (|| {
        let mut metadata = ("n/a".to_owned(), "n/a".to_owned());
        if matches!(removal, Removal::Prune) {
            return GitCommand::new()
                .repo(path)
                .args(["worktree", "prune"])
                .run_output()
                .map(|_| ("pruned_metadata", metadata))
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
            let rev = GitCommand::new()
                .repo(&target)
                .args(["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"])
                .run_output()
                .map_err(|_| "ref_query_failed")?;
            let rev = std::str::from_utf8(&rev.stdout).map_err(|_| "ref_query_failed")?;
            let (head, branch) = rev.trim_end().split_once('\n').ok_or("ref_query_failed")?;
            let branch = branch
                .strip_prefix("refs/heads/")
                .or((branch == "HEAD").then_some("detached"))
                .ok_or("ref_query_failed")?;
            metadata = (branch.to_owned(), head.to_owned());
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
        Ok(("removed_unowned", metadata))
    })();
    match &result {
        Ok((reason, (branch, head))) => {
            tracing::info!(path = %path.display(), reason, branch, head, "worktree cleanup completed");
        }
        Err(reason) => log_preserved(path, reason),
    }
    result.map(|_| ())
}
