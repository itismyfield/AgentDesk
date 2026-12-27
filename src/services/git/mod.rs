use crate::config::Config;
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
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
pub use worktree_resolver::{ManagedWorktreeCleanup, cleanup_managed_worktree};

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

fn git_ref_exists(repo_dir: &str, git_ref: &str) -> bool {
    git_stdout_trimmed(repo_dir, &["rev-parse", "--verify", git_ref]).is_some()
}

pub fn origin_default_branch(repo_dir: &str) -> Option<String> {
    let target = GitCommand::new()
        .repo(repo_dir)
        .args([
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ])
        .run_text()
        .ok()?;
    let branch = target.trim().strip_prefix("origin/")?;
    (!branch.is_empty() && git_ref_exists(repo_dir, &format!("refs/remotes/origin/{branch}")))
        .then(|| branch.to_string())
}

fn upstream_base_ref(repo_dir: &str) -> String {
    if let Some(branch) = origin_default_branch(repo_dir) {
        return format!("origin/{branch}");
    }
    if git_ref_exists(repo_dir, "origin/main") {
        "origin/main".to_string()
    } else {
        "main".to_string()
    }
}

pub fn git_mainline_issue_numbers(repo_dir: &str) -> Result<Vec<i64>, String> {
    static ISSUE_RE: OnceLock<Regex> = OnceLock::new();
    let regex = ISSUE_RE.get_or_init(|| Regex::new(r"#(\d+)").expect("valid issue regex"));

    let mut branches = match origin_default_branch(repo_dir) {
        Some(branch) => vec![branch.clone(), format!("origin/{branch}")],
        None => Vec::new(),
    };
    for fallback in ["main", "master"] {
        if !branches.iter().any(|branch| branch == fallback) {
            branches.push(fallback.to_string());
        }
    }

    let mut last_error: Option<String> = None;
    for branch in branches {
        let output = git_command()
            .args(["log", "--format=%s", "--first-parent", &branch])
            .current_dir(repo_dir)
            .output()
            .map_err(|error| format!("git log {branch}: {error}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            last_error = Some(if stderr.is_empty() {
                format!("git log {branch} failed")
            } else {
                format!("git log {branch} failed: {stderr}")
            });
            continue;
        }

        let subjects = String::from_utf8_lossy(&output.stdout);
        let mut issues = BTreeSet::new();
        for capture in regex.captures_iter(&subjects) {
            if let Some(issue) = capture
                .get(1)
                .and_then(|matched| matched.as_str().parse::<i64>().ok())
            {
                issues.insert(issue);
            }
        }
        return Ok(issues.into_iter().collect());
    }

    Err(last_error.unwrap_or_else(|| "git log main failed".to_string()))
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
