use super::worktree_cleanup::{Preservation, Removal, cleanup as remove_worktree, log_preserved};
use super::{
    BaseRefUse, ProjectRepo, git_command, git_stdout_trimmed, restored_worktree_belongs_to_parent,
    upstream_base_ref,
};
use crate::config::Config;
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
    AnyBranch,
}

pub fn usable_place(place: &Path) -> Result<(), &'static str> {
    real_place(place)?;
    writable_place(place)
}

pub fn real_place(place: &Path) -> Result<(), &'static str> {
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
    Ok(())
}

pub fn writable_place(place: &Path) -> Result<(), &'static str> {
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

fn worktree_head_is_on_a_branch(worktree_path: &str) -> Option<bool> {
    let head = git_stdout_trimmed(worktree_path, &["rev-parse", "HEAD"])
        .filter(|head| !head.is_empty())?;
    let contains = format!("--contains={head}");
    let refs = [
        "for-each-ref",
        "--count=1",
        &contains,
        "refs/heads/",
        "refs/remotes/",
    ];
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
            KeptUntil::AnyBranch => (
                worktree_head_is_on_a_branch(worktree_path),
                "unbranched_or_branch_check_failed",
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

pub struct MergeConflict {
    pub revision: String,
    pub files: Vec<String>,
}

pub fn project_tree(
    ProjectRepo(repo): ProjectRepo,
    name: &str,
    branch: Option<&str>,
    base: Option<&str>,
    place: Option<&Path>,
) -> anyhow::Result<(String, Option<MergeConflict>)> {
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
    let git = |dir: &str, args: &[&str]| -> anyhow::Result<String> {
        let output = git_command().args(args).current_dir(dir).output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut lines = stderr.lines().chain(stdout.lines()).map(str::trim);
        ensure!(
            output.status.success(),
            "git {} failed: {}",
            args[0],
            lines
                .find(|line| !line.is_empty())
                .map_or_else(|| output.status.to_string(), str::to_owned)
        );
        Ok(stdout.trim().to_owned())
    };
    let base = match base {
        Some(base) => {
            let known = format!("{base}^{{commit}}");
            if git(
                &repo,
                &["rev-parse", "--verify", "--end-of-options", &known],
            )
            .is_err()
            {
                let fetch = ["fetch", "--no-tags", "--end-of-options", "origin", base];
                git(&repo, &fetch).with_context(|| {
                    format!("앞 단계의 커밋 {base}을 origin에서 받지 못했습니다. 그 커밋을 만든 컴퓨터에서 올렸는지 확인해 주세요")
                })?;
            }
            base.to_owned()
        }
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
    let mut conflict = None;
    if branch.is_some() {
        if git(path, &["merge-base", "HEAD", &revision])? != revision {
            let unmerged = || -> anyhow::Result<Vec<String>> {
                let names = git(path, &["diff", "--name-only", "--diff-filter=U", "-z"])?;
                let names = names.split('\0').filter(|name| !name.is_empty());
                Ok(names.map(str::to_owned).collect())
            };
            let mut files = unmerged()?;
            if files.is_empty() {
                if !git(path, &["status", "--porcelain"])?.is_empty() {
                    git(path, &["add", "--all"])?;
                    git(path, &["commit", "-m", "WIP"])?;
                }
                if let Err(error) = git(path, &["merge", "--no-edit", &revision]) {
                    files = unmerged()?;
                    let aborted = git(path, &["merge", "--abort"]);
                    if files.is_empty() {
                        return Err(error);
                    }
                    aborted?;
                }
            }
            conflict = (!files.is_empty()).then_some(MergeConflict { revision, files });
        }
    } else {
        git(path, &["checkout", "--force", "--detach", &revision])?;
        git(path, &["clean", "-fd"])?;
    }
    Ok((path.to_owned(), conflict))
}

pub async fn missing_files(
    config: &Config,
    repo: String,
    paths: Vec<String>,
) -> Option<Vec<String>> {
    let repo = super::project_repo(config, repo).await.ok()?;
    let check = move || {
        let base = upstream_base_ref(repo.path(), BaseRefUse::Project).ok()?;
        let missing = |path: &String| {
            let spec = format!("{base}:{path}");
            git_stdout_trimmed(repo.path(), &["cat-file", "-e", &spec]).is_none()
        };
        Some(paths.into_iter().filter(missing).collect())
    };
    tokio::task::spawn_blocking(check).await.ok()?
}

pub fn clean_review(path: &str, commit: &str) -> bool {
    let status = ["status", "--porcelain", "--untracked-files=all"];
    git_stdout_trimmed(path, &["rev-parse", "HEAD"]).as_deref() == Some(commit)
        && git_stdout_trimmed(path, &status).as_deref() == Some("")
}
