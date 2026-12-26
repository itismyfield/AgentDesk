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
pub type RemovalResult = Result<(), RemovalRefusal>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovalRefusal {
    pub reason: Preservation,
    pub failed: bool,
}

impl RemovalRefusal {
    pub const fn failed(reason: Preservation) -> Self {
        Self {
            reason,
            failed: true,
        }
    }
}

impl From<Preservation> for RemovalRefusal {
    fn from(reason: Preservation) -> Self {
        Self {
            reason,
            failed: false,
        }
    }
}

pub type PreservedCounts = BTreeMap<Preservation, u64>;

pub fn log_preserved(path: &Path, reason: Preservation) {
    tracing::info!(path = %path.display(), reason, "worktree preserved");
}

pub fn record_preserved(counts: &mut PreservedCounts, path: &Path, reason: Preservation) {
    log_preserved(path, reason);
    *counts.entry(reason).or_default() += 1;
}

pub fn cleanup(path: &Path, removal: Removal<'_>) -> RemovalResult {
    let result = (|| -> Result<_, RemovalRefusal> {
        let mut metadata = ("n/a".to_owned(), "n/a".to_owned());
        if matches!(removal, Removal::Prune) {
            return GitCommand::new()
                .repo(path)
                .args(["worktree", "prune"])
                .run_output()
                .map(|_| ("pruned_metadata", metadata))
                .map_err(|_| "prune_failed".into());
        }
        let target = path.canonicalize().map_err(|_| "path_unavailable")?;
        let command = if let Removal::Git(repo, force, dropping_branch) = removal {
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
            let refs = GitCommand::new()
                .repo(&target)
                .args([
                    "for-each-ref",
                    &format!("--contains={head}"),
                    "--format=%(if)%(symref)%(then)%(else)%(refname)%(end)",
                ])
                .run_output()
                .map_err(|_| "ref_query_failed")?;
            if !refs.stdout.split(|byte| *byte == b'\n').any(|name| {
                let name = name.strip_suffix(b"\r").unwrap_or(name);
                !name.is_empty()
                    && !name.starts_with(b"refs/worktree/")
                    && !name.starts_with(b"refs/bisect/")
                    && !name.starts_with(b"refs/rewritten/")
                    && dropping_branch.is_none_or(|branch| {
                        name.strip_prefix(b"refs/heads/") != Some(branch.as_bytes())
                    })
            }) {
                return Err("unreachable_head".into());
            }
            metadata = (branch.to_owned(), head.to_owned());
            let mut command = GitCommand::new().repo(repo).args(["worktree", "remove"]);
            if force {
                command = command.arg("--force");
            }
            Some(command.arg("--").arg(&target))
        } else {
            if !matches!(target.join(".git").symlink_metadata(), Err(error) if error.kind() == ErrorKind::NotFound)
            {
                return Err("git_pointer_present_or_unreadable".into());
            }
            None
        };
        if cwd::has_live_cwd(&target).map_err(|_| "cwd_query_failed")? {
            return Err("live_cwd".into());
        }
        if let Some(command) = command {
            command
                .run_output()
                .map_err(|_| RemovalRefusal::failed("git_remove_failed"))?;
        } else {
            std::fs::remove_dir_all(path)
                .map_err(|_| RemovalRefusal::failed("plain_remove_failed"))?;
        }
        if !matches!(target.symlink_metadata(), Err(error) if error.kind() == ErrorKind::NotFound) {
            return Err("removal_unconfirmed".into());
        }
        Ok(("removed_unowned", metadata))
    })();
    match &result {
        Ok((reason, (branch, head))) => {
            tracing::info!(path = %path.display(), reason, branch, head, "worktree cleanup completed");
        }
        Err(refusal) => log_preserved(path, refusal.reason),
    }
    result.map(|_| ())
}
