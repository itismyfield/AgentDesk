use super::worktree_cleanup::{Preservation, Removal, cleanup as remove_worktree, log_preserved};
use super::{
    BaseRefUse, ProjectRepo, git_command, git_stdout_trimmed, restored_worktree_belongs_to_parent,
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

const LOCK_REASON: &str = "agentdesk project worktree";

#[derive(Clone, Copy, PartialEq)]
pub enum KeptUntil {
    Mainline,
    AnyRemote,
}

pub fn usable_place(place: &Path) -> Result<(), &'static str> {
    if !place.is_absolute() {
        return Err("절대 경로로 적어 주세요");
    }
    let found = place
        .canonicalize()
        .map_err(|_| "폴더를 찾지 못했어요. 디스크 연결과 경로를 확인해 주세요")?;
    if found != place {
        return Err("링크나 줄임 없이 실제 폴더의 경로를 적어 주세요");
    }
    if !found.is_dir() {
        return Err("폴더가 아니에요");
    }
    tempfile::tempfile_in(place)
        .map(drop)
        .map_err(|_| "폴더에 쓸 수 없어요. 권한과 디스크 상태를 확인해 주세요")
}

pub fn mount_point(place: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let device = |path: &Path| path.metadata().map(|meta| meta.dev()).ok();
        place
            .parent()
            .is_none_or(|parent| device(parent) != device(place))
    }
    #[cfg(not(unix))]
    place.parent().is_none()
}

fn managed_worktrees_root(repo_dir: &str, place: Option<&Path>) -> Option<PathBuf> {
    let name = Path::new(repo_dir)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let safe = name.replace(
        |c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'),
        "-",
    );
    let segment = safe.trim_matches('-');
    let root = place.map(Path::to_path_buf).or_else(worktrees_root)?;
    Some(root.join(if segment.is_empty() { "repo" } else { segment }))
}

fn worktree_head_is_merged_to_mainline(repo_dir: &str, worktree_path: &str) -> Option<bool> {
    let head = git_stdout_trimmed(worktree_path, &["rev-parse", "HEAD"])
        .filter(|head| !head.is_empty())?;
    let base_ref = upstream_base_ref(repo_dir, BaseRefUse::Cleanup).ok()?;
    let status = git_command()
        .args(["merge-base", "--is-ancestor", &head, &base_ref])
        .current_dir(repo_dir)
        .status()
        .ok()?;
    Some(status.success())
}

fn worktree_head_is_on_a_remote(worktree_path: &str) -> Option<bool> {
    let head = git_stdout_trimmed(worktree_path, &["rev-parse", "HEAD"])
        .filter(|head| !head.is_empty())?;
    let contains = format!("--contains={head}");
    let refs = ["for-each-ref", "--count=1", &contains, "refs/remotes/"];
    git_stdout_trimmed(worktree_path, &refs).map(|refs| !refs.is_empty())
}

fn locked_by_us(worktree_path: &str) -> bool {
    super::linked_repository(worktree_path)
        .and_then(|(mark, _)| std::fs::read_to_string(mark.with_file_name("locked")).ok())
        .is_some_and(|reason| reason.trim() == LOCK_REASON)
}

fn lock_tree(repo: &str, path: &str) {
    let args = ["worktree", "lock", "--reason", LOCK_REASON, path];
    git_stdout_trimmed(repo, &args);
}

pub fn cleanup_managed_worktree(
    repo_dir: &str,
    worktree_path: &str,
    until: KeptUntil,
) -> ManagedWorktreeCleanup {
    let mut cleanup = ManagedWorktreeCleanup::default();
    let path = Path::new(worktree_path);
    let source = super::worktree_source(worktree_path, None, true)
        .ok()
        .flatten();
    let repo = source.as_deref().unwrap_or(repo_dir);
    let place = super::marked_tree(worktree_path)
        .filter(|tree| tree == path)
        .and_then(|tree| tree.parent()?.parent().map(Path::to_path_buf));
    let inside = |place| super::under_root(managed_worktrees_root(repo, place), worktree_path);
    if source.is_none()
        || !(inside(None) || place.is_some() && inside(place.as_deref()))
        || !restored_worktree_belongs_to_parent(repo_dir, worktree_path)
    {
        cleanup.skipped_unmanaged += 1;
        cleanup.preserved = Some("unmanaged_or_missing");
    } else if git_stdout_trimmed(worktree_path, &["status", "--porcelain"])
        .is_none_or(|status| !status.is_empty())
    {
        cleanup.skipped_dirty += 1;
        cleanup.preserved = Some("dirty_or_status_failed");
    } else {
        let (settled, reason) = match until {
            KeptUntil::Mainline => (
                worktree_head_is_merged_to_mainline(repo, worktree_path),
                "unmerged_or_merge_check_failed",
            ),
            KeptUntil::AnyRemote => (
                worktree_head_is_on_a_remote(worktree_path),
                "unpushed_or_remote_check_failed",
            ),
        };
        if settled != Some(true) {
            cleanup.skipped_unmerged += 1;
            cleanup.preserved = Some(reason);
        }
    }
    if let Some(reason) = cleanup.preserved {
        log_preserved(path, reason);
        return cleanup;
    }
    let locked = locked_by_us(worktree_path);
    if locked {
        git_stdout_trimmed(repo, &["worktree", "unlock", worktree_path]);
    }
    let removed = remove_worktree(path, Removal::Git(Path::new(repo), false, None));
    if locked && removed.is_err() {
        lock_tree(repo, worktree_path);
    }
    let repo = Path::new(repo);
    match removed {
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
    place: Option<&Path>,
) -> anyhow::Result<String> {
    use anyhow::{Context, ensure};
    let root = managed_worktrees_root(&repo, place).context("worktree root")?;
    let mut dirs = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
    match dirs.recursive(place.is_none()).create(&root) {
        Err(error) if place.is_some() && error.kind() == std::io::ErrorKind::AlreadyExists => {}
        made => made?,
    }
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
        git_stdout_trimmed(&repo, &["worktree", "unlock", path]);
        git_stdout_trimmed(&repo, &["worktree", "remove", path]);
        let add = ["worktree", "add", "--lock", "--reason", LOCK_REASON];
        let add = &add[..if place.is_some() { add.len() } else { 2 }];
        let args = match branch {
            None => vec!["--detach", path, &revision],
            Some(b) if super::git_ref_exists(&repo, &format!("refs/heads/{b}")) => vec![path, b],
            Some(b) => vec!["-b", b, path, &revision],
        };
        git(&repo, &[add, &args].concat())?;
        super::record_worktree_workspace(path, &repo)?;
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
