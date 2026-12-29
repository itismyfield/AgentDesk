use super::worktree_cleanup::{Preservation, Removal, cleanup as remove_worktree, log_preserved};
use super::{
    BaseRefUse, GitCommand, ProjectRepo, git_command, git_stdout_trimmed, repo_resolver,
    upstream_base_ref,
};
use crate::services::runtime_store::worktrees_root;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct ManagedWorktreeCleanup {
    pub removed: usize,
    pub skipped_dirty: usize,
    pub skipped_unmerged: usize,
    pub skipped_unmanaged: usize,
    pub failed: usize,
    pub preserved: Option<Preservation>,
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
    worktrees_root().map(|root| root.join(repo_name))
}

fn git_dir(path: &str, kind: &str) -> Option<PathBuf> {
    let dir = GitCommand::new()
        .repo(path)
        .args(["rev-parse", "--path-format=absolute", kind])
        .run_text()
        .ok()?;
    Path::new(dir.trim()).canonicalize().ok()
}

fn linked_repository(path: &str) -> Option<PathBuf> {
    let common = git_dir(path, "--git-common-dir")?;
    (git_dir(path, "--git-dir")? != common).then_some(common)
}

pub fn restored_worktree_belongs_to_parent(parent: &str, path: &str) -> bool {
    linked_repository(path).is_some_and(|dir| git_dir(parent, "--git-common-dir") == Some(dir))
}

pub fn is_managed_worktree_path(path: &str) -> bool {
    let Some(root) = worktrees_root() else {
        return false;
    };
    let candidate = PathBuf::from(path);
    candidate
        .canonicalize()
        .unwrap_or(candidate)
        .starts_with(root.canonicalize().unwrap_or(root))
}

pub fn workspace_for_worktree(path: &str) -> Result<Option<String>, String> {
    if !is_managed_worktree_path(path) {
        return Ok(None);
    }
    let Some(common) = linked_repository(path) else {
        return Ok(None);
    };
    let listed = GitCommand::new()
        .repo(path)
        .args(["worktree", "list", "--porcelain", "-z"])
        .run_text()
        .map_err(|e| e.to_string())?;
    let trees = listed
        .split('\0')
        .filter_map(|line| line.strip_prefix("worktree "));
    let main = trees.clone().next().ok_or("missing main worktree")?;
    let roots: std::collections::HashSet<_> = crate::config::configured_workspaces()
        .into_iter()
        .filter_map(|root| Path::new(&root).canonicalize().ok())
        .collect();
    let mut registered = trees.filter(|tree| {
        Path::new(tree)
            .canonicalize()
            .is_ok_and(|p| roots.contains(&p))
    });
    let workspace = registered
        .next()
        .map(str::to_owned)
        .or_else(|| repo_resolver::project_workspace(path))
        .unwrap_or_else(|| main.to_owned());
    if registered.next().is_some() || git_dir(&workspace, "--git-common-dir") != Some(common) {
        return Err("cannot identify a unique worktree workspace".into());
    }
    Ok(Some(workspace))
}

fn is_managed_project_tree(repo: &str, path: &str) -> bool {
    let root = managed_worktrees_root(repo).and_then(|p| p.canonicalize().ok());
    root.is_some_and(|root| {
        Path::new(path)
            .canonicalize()
            .is_ok_and(|p| p.starts_with(root))
    }) && restored_worktree_belongs_to_parent(repo, path)
}

fn worktree_head_is_merged_to_mainline(repo_dir: &str, worktree_path: &str) -> Option<bool> {
    let head = git_stdout_trimmed(worktree_path, &["rev-parse", "HEAD"])
        .filter(|head| !head.is_empty())?;
    let base_ref = upstream_base_ref(repo_dir, BaseRefUse::Project).ok()?;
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
    let project = repo_resolver::project_workspace(repo_dir);
    let repo_dir = project.as_deref().unwrap_or(repo_dir);
    if !is_managed_project_tree(repo_dir, worktree_path) {
        cleanup.skipped_unmanaged += 1;
        cleanup.preserved = Some("unmanaged_or_missing");
    } else if git_stdout_trimmed(worktree_path, &["status", "--porcelain"])
        .is_none_or(|status| !status.is_empty())
    {
        cleanup.skipped_dirty += 1;
        cleanup.preserved = Some("dirty_or_status_failed");
    } else if worktree_head_is_merged_to_mainline(repo_dir, worktree_path) != Some(true) {
        cleanup.skipped_unmerged += 1;
        cleanup.preserved = Some("unmerged_or_merge_check_failed");
    }
    if let Some(reason) = cleanup.preserved {
        log_preserved(path, reason);
        return cleanup;
    }
    let repo = Path::new(repo_dir);
    match remove_worktree(path, Removal::Git(repo, false, None)) {
        Ok(()) => {
            let _ = remove_worktree(repo, Removal::Prune);
            cleanup.removed += 1;
        }
        Err(failure) => {
            cleanup.preserved = Some(failure.reason);
            cleanup.failed += usize::from(failure.removal_failed);
        }
    }
    cleanup
}

pub fn project_tree(
    ProjectRepo(repo): ProjectRepo,
    name: &str,
    branch: Option<&str>,
    base: Option<&str>,
) -> anyhow::Result<String> {
    use anyhow::{Context, ensure};
    let root = managed_worktrees_root(&repo).context("worktree root")?;
    let mut dirs = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
    dirs.recursive(true).create(&root)?;
    let tree = root.join(name);
    let trusted = root.canonicalize()? == root && !tree.is_symlink();
    ensure!(trusted, "worktree alias");
    ensure!(tree.parent() == Some(root.as_path()), "worktree name");
    let lock = std::fs::File::open(&root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = lock.metadata()?;
        // SAFETY: geteuid has no preconditions.
        let owner = unsafe { libc::geteuid() };
        let trusted = meta.uid() == owner && meta.mode() & 0o022 == 0;
        ensure!(trusted, "worktree root permissions");
    }
    lock.try_lock().map_err(std::io::Error::from)?;
    let path = tree.to_str().context("worktree path")?;
    let git = |dir: &str, args: &[&str]| {
        git_stdout_trimmed(dir, args).with_context(|| format!("git {} failed", args[0]))
    };
    let base = match base {
        Some(base) => base.to_owned(),
        None => upstream_base_ref(&repo, BaseRefUse::Project).map_err(anyhow::Error::msg)?,
    };
    let spec = format!("{base}^{{commit}}");
    let revision = git(&repo, &["rev-parse", "--verify", "--end-of-options", &spec])?;
    if !tree.exists() {
        let add = ["worktree", "add"];
        let args = match branch {
            None => vec!["--detach", path, &revision],
            Some(b) if super::git_ref_exists(&repo, &format!("refs/heads/{b}")) => vec![path, b],
            Some(b) => vec!["-b", b, path, &revision],
        };
        git(&repo, &[&add[..], &args].concat())?;
    }
    let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    ensure!(
        tree.canonicalize()? == tree
            && git(path, &["rev-parse", "--show-toplevel"])? == path
            && git(path, &common)? == git(&repo, &common)?,
        "foreign worktree"
    );
    let actual = git(path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    ensure!(actual == branch.unwrap_or("HEAD"), "worktree branch");
    if branch.is_some() {
        if git(path, &["merge-base", "HEAD", &revision])? != revision {
            if !git(path, &["status", "--porcelain"])?.is_empty() {
                git(path, &["add", "--all"])?;
                git(path, &["commit", "-m", "WIP"])?;
            }
            if let Err(error) = git(path, &["merge", "--no-edit", &revision]) {
                let _ = git(path, &["merge", "--abort"]);
                return Err(error);
            }
        }
    } else {
        git(path, &["checkout", "--force", "--detach", &revision])?;
        git(path, &["clean", "-fd"])?;
    }
    Ok(path.to_owned())
}

pub fn clean_review(path: &str, commit: &str) -> bool {
    let status = ["status", "--porcelain", "--untracked-files=all"];
    git_stdout_trimmed(path, &["rev-parse", "HEAD"]).as_deref() == Some(commit)
        && git_stdout_trimmed(path, &status).as_deref() == Some("")
}
