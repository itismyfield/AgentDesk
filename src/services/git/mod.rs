use crate::config::Config;
use crate::services::runtime_store::worktrees_root;
use regex::Regex;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub mod repo_resolver;
pub mod runner;
pub mod worktree_cleanup;
pub mod worktree_resolver;

pub use repo_resolver::{
    is_no_repo_mapping_error, resolve_repo_dir, resolve_repo_dir_for_id,
    resolve_repo_dir_for_target,
};
#[allow(unused_imports)]
pub use runner::{GitCommand, GitCommandError};
pub use worktree_resolver::{KeptUntil, ManagedWorktreeCleanup, cleanup_managed_worktree};

pub(crate) fn git_command() -> std::process::Command {
    crate::services::platform::binary_resolver::git_command()
}

fn git_stdout_trimmed(dir: impl AsRef<Path>, args: &[&str]) -> Option<String> {
    git_command()
        .args(args)
        .current_dir(dir)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub struct ProjectRepo(String);

impl ProjectRepo {
    pub fn path(&self) -> &str {
        &self.0
    }
}

pub async fn project_repo(config: &Config, id: String) -> Result<ProjectRepo, String> {
    let path = repo_resolver::mapped_path(config, id.trim());
    tokio::task::spawn_blocking(move || {
        let id = id.trim();
        let mapped = path.map(repo_resolver::canonical_dir);
        let dir = repo_resolver::resolve_repo_mapping(id, mapped, true)
            .map_err(|error| error.to_string())?;
        let path = Path::new(&dir);
        let trusted = !id.is_empty() && path.canonicalize().is_ok_and(|p| p == path);
        trusted
            .then_some(ProjectRepo(dir))
            .ok_or_else(|| repo_resolver::unmapped(id))
    })
    .await
    .map_err(|error| error.to_string())?
}

fn git_dir(path: &str, kind: &str) -> Option<PathBuf> {
    let args = ["rev-parse", "--path-format=absolute", kind];
    let dir = GitCommand::new().repo(path).args(args).run_text().ok()?;
    Path::new(dir.trim()).canonicalize().ok()
}

const WORKSPACE_MARK: &str = "agentdesk-workspace";

fn linked_repository(path: &str) -> Option<(PathBuf, PathBuf)> {
    let common = git_dir(path, "--git-common-dir")?;
    let dir = git_dir(path, "--git-dir")?;
    (dir != common).then(|| (dir.join(WORKSPACE_MARK), common))
}

pub fn record_worktree_workspace(path: &str, parent: &str) -> std::io::Result<()> {
    use std::io::Write;
    let (file, _) =
        linked_repository(path).ok_or_else(|| std::io::Error::other("not a linked worktree"))?;
    let parent = std::path::absolute(parent)?;
    std::fs::File::create_new(file)?.write_all(parent.as_os_str().as_encoded_bytes())
}

pub fn restored_worktree_belongs_to_parent(parent: &str, path: &str) -> bool {
    linked_repository(path).is_some_and(|(_, dir)| git_dir(parent, "--git-common-dir") == Some(dir))
}

fn under_root(root: Option<PathBuf>, path: &str) -> bool {
    let root = root.and_then(|dir| dir.canonicalize().ok());
    root.is_some_and(|dir| {
        Path::new(path)
            .canonicalize()
            .is_ok_and(|p| p.starts_with(dir))
    })
}

pub fn is_managed_worktree_path(path: &str) -> bool {
    under_root(worktrees_root(), path) || marked_tree(path).is_some()
}

fn marked_tree(path: &str) -> Option<PathBuf> {
    let path = Path::new(path).canonicalize().ok()?;
    let tree = path.ancestors().find(|dir| dir.join(".git").exists())?;
    let pointer = std::fs::read_to_string(tree.join(".git")).ok()?;
    let dir = tree.join(pointer.trim_end().strip_prefix("gitdir: ")?);
    dir.join(WORKSPACE_MARK)
        .is_file()
        .then(|| tree.to_path_buf())
}

pub fn workspace_for_worktree(path: &str, parent: Option<&str>) -> Result<Option<String>, String> {
    worktree_source(path, parent, false)
}

fn worktree_source(
    path: &str,
    parent: Option<&str>,
    cleanup: bool,
) -> Result<Option<String>, String> {
    if !is_managed_worktree_path(path) {
        return Ok(None);
    }
    let Some((file, common)) = linked_repository(path) else {
        return Ok(None);
    };
    let belongs = |p: &str| git_dir(p, "--git-common-dir").as_ref() == Some(&common);
    match std::fs::read_to_string(file) {
        Ok(p) if Path::new(&p).is_absolute() && belongs(&p) => return Ok(Some(p)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err("invalid worktree source".into()),
    }
    if let Some(p) = parent.filter(|p| !is_managed_worktree_path(p) && belongs(p)) {
        return Ok(Some(p.to_owned()));
    }
    let project =
        repo_resolver::repo_id_for_dir(path).and_then(|id| repo_resolver::configured_repo_dir(&id));
    if cleanup
        && project
            .as_deref()
            .is_some_and(|p| git_dir(p, "--git-common-dir").is_none())
    {
        return Err("unavailable project workspace".into());
    }
    let args = ["worktree", "list", "--porcelain", "-z"];
    let listed = GitCommand::new()
        .repo(path)
        .args(args)
        .run_text()
        .map_err(|e| e.to_string())?;
    let trees = listed
        .split('\0')
        .filter_map(|line| line.strip_prefix("worktree "));
    let main = trees.clone().next().ok_or("missing main worktree")?;
    let roots: BTreeSet<_> = crate::config::configured_workspaces()
        .into_iter()
        .chain(project)
        .filter_map(|root| Path::new(&root).canonicalize().ok())
        .collect();
    let mut matches = trees.filter(|p| {
        Path::new(p)
            .canonicalize()
            .is_ok_and(|dir| roots.contains(&dir))
    });
    let chosen = match (matches.next(), matches.next()) {
        (Some(only), None) => only,
        (_, Some(_)) if cleanup => return Err("ambiguous worktree source".into()),
        _ => main,
    };
    belongs(chosen)
        .then(|| Some(chosen.to_owned()))
        .ok_or("foreign worktree source".into())
}

fn git_ref_exists(repo_dir: &str, git_ref: &str) -> bool {
    git_stdout_trimmed(repo_dir, &["show-ref", "--verify", "--quiet", git_ref]).is_some()
}

pub enum BaseRefUse {
    NewSession,
    Project,
    Cleanup,
    IssueScan,
}

pub fn upstream_base_ref(repo_dir: &str, usage: BaseRefUse) -> Result<String, String> {
    let workspace = workspace_for_worktree(repo_dir, None)?;
    let repo_dir = workspace.as_deref().unwrap_or(repo_dir);
    let query = |args: &[&str]| match GitCommand::new().repo(repo_dir).args(args).run_text() {
        Ok(value) => Ok(value.trim().to_owned()),
        Err(error) if error.status_code() == Some(1) => Ok(String::new()),
        Err(error) => Err(error.to_string()),
    };
    let head = query(&["symbolic-ref", "--quiet", "HEAD"])?;
    let (branch, remote) = match head.strip_prefix("refs/heads/") {
        Some(branch) => (
            branch,
            query(&["config", "--get", &format!("branch.{branch}.remote")])?,
        ),
        None => ("", String::new()),
    };
    let remote = match remote.as_str() {
        "" | "." => "origin",
        name => name,
    };
    let prefix = format!("refs/remotes/{remote}/");
    let head = query(&["symbolic-ref", "--quiet", &format!("{prefix}HEAD")])?;
    if head.starts_with(&prefix) && git_ref_exists(repo_dir, &head) {
        return Ok(head);
    }
    let main = format!("{prefix}main");
    if git_ref_exists(repo_dir, &main) {
        return Ok(main);
    }
    if remote != "origin" {
        let upstream = format!("{branch}@{{upstream}}");
        return git_stdout_trimmed(
            repo_dir,
            &[
                "rev-parse",
                "--verify",
                "--symbolic-full-name",
                "--end-of-options",
                &upstream,
            ],
        )
        .filter(|target| target.starts_with(&prefix))
        .ok_or_else(|| format!("No mainline for branch {branch} in {repo_dir}"));
    }
    if matches!(usage, BaseRefUse::Cleanup) {
        return Err(format!("Missing remote mainline in {repo_dir}"));
    }
    if matches!(usage, BaseRefUse::NewSession) {
        if GitCommand::new()
            .repo(repo_dir)
            .args(["fetch", "origin", "main", "--depth=1"])
            .run_output()
            .is_ok()
            && git_ref_exists(repo_dir, &main)
        {
            return Ok(main);
        }
        tracing::warn!("origin/main unavailable after fetch in {repo_dir}, using local main");
    }
    if matches!(usage, BaseRefUse::IssueScan) && !git_ref_exists(repo_dir, "refs/heads/main") {
        return Ok("refs/heads/master".to_owned());
    }
    Ok("refs/heads/main".to_owned())
}

pub fn git_mainline_issue_numbers(repo_dir: &str) -> Result<Vec<i64>, String> {
    static ISSUE_RE: OnceLock<Regex> = OnceLock::new();
    let regex = ISSUE_RE.get_or_init(|| Regex::new(r"#(\d+)").expect("valid issue regex"));
    let branch = upstream_base_ref(repo_dir, BaseRefUse::IssueScan)?;
    let tip = || {
        GitCommand::new()
            .repo(repo_dir)
            .args(["rev-parse", "--verify", &branch])
            .run_text()
            .map_err(|error| error.to_string())
    };
    let revision = tip()?;
    let output = git_command()
        .args([
            "log",
            "--format=%s",
            "--first-parent",
            revision.trim(),
            "--",
        ])
        .current_dir(repo_dir)
        .output()
        .map_err(|error| format!("git log {branch}: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git log {branch} failed: {}", stderr.trim()));
    }
    let subjects = String::from_utf8_lossy(&output.stdout);
    let issues: BTreeSet<i64> = regex
        .captures_iter(&subjects)
        .filter_map(|capture| capture[1].parse().ok())
        .collect();
    if tip()? != revision {
        return Err(format!("mainline changed during issue scan: {branch}"));
    }
    Ok(issues.into_iter().collect())
}

pub fn parse_github_repo_from_remote(remote: &str) -> Option<String> {
    let trimmed = remote.trim().trim_end_matches(".git");
    let path = trimmed
        .strip_prefix("git@github.com:")
        .or_else(|| trimmed.strip_prefix("ssh://git@github.com/"))
        .or_else(|| trimmed.strip_prefix("https://github.com/"))
        .or_else(|| trimmed.strip_prefix("http://github.com/"))?
        .trim_matches('/');
    let mut parts = path.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}
