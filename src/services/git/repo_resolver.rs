use std::path::{Path, PathBuf};

use super::git_command;

fn safe_canonicalize(path: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    strip_unc_prefix(canonical)
}

fn strip_unc_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    let _ = &path;
    path
}

pub fn resolve_repo_dir() -> Option<String> {
    if let Ok(d) = std::env::var("AGENTDESK_REPO_DIR") {
        let trimmed = d.trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }

    let is_git_dir = |p: &Path| p.join(".git").exists();

    let mut candidates = Vec::new();
    if let Some(root) = crate::config::runtime_root() {
        candidates.push(root.join("workspaces").join("agentdesk"));
    }
    for ws in &candidates {
        if is_git_dir(ws) {
            return Some(ws.to_string_lossy().into_owned());
        }
    }

    let legacy = dirs::home_dir().map(|h| h.join("AgentDesk"));
    if let Some(ref p) = legacy {
        if is_git_dir(p) {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    legacy.map(|p| p.to_string_lossy().into_owned())
}

pub(crate) fn looks_like_explicit_repo_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }

    if trimmed.starts_with(r"\\?\UNC\") || trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return true;
    }

    let trimmed = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix(r"\\.\"))
        .unwrap_or(trimmed);

    if trimmed.starts_with('/')
        || trimmed.starts_with("~/")
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
    {
        return true;
    }

    let bytes = trimmed.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn configured_repo_dir(repo_id: &str) -> Option<String> {
    mapped_dir(&crate::config::runtime_config_optional()?, repo_id)
}

fn mapped_dir(config: &crate::config::Config, repo_id: &str) -> Option<String> {
    let base_dir = config.runtime_source.as_ref()?.path.parent()?;
    let raw = config.github.repo_dirs.get(repo_id)?.trim();
    if raw.is_empty() {
        return None;
    }

    let path = crate::utils::format::expand_tilde_path(raw);
    let resolved = base_dir.join(path);
    Some(safe_canonicalize(&resolved).to_string_lossy().into_owned())
}

pub(crate) fn repo_id_for_dir(repo_dir: &str) -> Option<String> {
    let remote = super::git_stdout_trimmed(repo_dir, &["config", "--get", "remote.origin.url"])?;
    super::parse_github_repo_from_remote(&remote)
}

fn ensure_git_worktree(path: &str) -> Result<(), String> {
    let output = git_command()
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(path)
        .output()
        .map_err(|e| format!("git rev-parse failed for '{}': {e}", path))?;
    if !output.status.success() {
        return Err(format!("'{}' is not a git worktree", path));
    }
    Ok(())
}

const NO_REPO_MAPPING_ERROR_PREFIX: &str = "No local repo mapping for";

pub fn is_no_repo_mapping_error(error: &str) -> bool {
    error.starts_with(NO_REPO_MAPPING_ERROR_PREFIX)
}

pub fn resolve_repo_dir_for_id(repo_id: Option<&str>) -> Result<Option<String>, String> {
    match repo_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => resolve_repo_mapping(id, false).map(Some),
        None => Ok(resolve_repo_dir()),
    }
}

pub(crate) fn verified_repo_dir(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && resolve_repo_mapping(id, true).is_ok()
}

fn resolve_repo_mapping(id: &str, require_origin: bool) -> Result<String, String> {
    if let Some(dir) = configured_repo_dir(id) {
        return check_mapping(id, dir, require_origin);
    }
    resolve_repo_dir()
        .filter(|dir| repo_id_for_dir(dir).is_some_and(|actual| actual.eq_ignore_ascii_case(id)))
        .ok_or_else(|| unmapped(id))
}

fn unmapped(id: &str) -> String {
    format!(
        "{NO_REPO_MAPPING_ERROR_PREFIX} '{id}'; configure github.repo_dirs.{id} in agentdesk config"
    )
}

fn check_mapping(id: &str, dir: String, require_origin: bool) -> Result<String, String> {
    let key = format!("github.repo_dirs.{id}");
    ensure_git_worktree(&dir).map_err(|why| format!("{key}: {why}"))?;
    match repo_id_for_dir(&dir) {
        Some(actual) if !actual.eq_ignore_ascii_case(id) => Err(format!(
            "{key}: Configured repo dir '{dir}' resolves to '{actual}' instead of requested '{id}'"
        )),
        None if require_origin => Err(format!("{key}: '{dir}' has no GitHub origin")),
        _ => Ok(dir),
    }
}

pub fn repo_warnings(config: &crate::config::Config) -> impl Iterator<Item = String> + '_ {
    config.github.repo_dirs.keys().filter_map(|id| {
        let dir = mapped_dir(config, id).ok_or_else(|| unmapped(id));
        dir.and_then(|dir| check_mapping(id, dir, true)).err()
    })
}

pub struct ProjectRepo(pub(super) String);

pub async fn project_repo(id: String) -> Result<ProjectRepo, String> {
    tokio::task::spawn_blocking(move || {
        let id = id.trim();
        let dir = resolve_repo_mapping(id, true)?;
        let path = Path::new(&dir);
        let trusted = !id.is_empty() && path.canonicalize().is_ok_and(|p| p == path);
        trusted
            .then_some(ProjectRepo(dir))
            .ok_or_else(|| unmapped(id))
    })
    .await
    .map_err(|error| error.to_string())?
}

pub fn resolve_repo_dir_for_target(target_repo: Option<&str>) -> Result<Option<String>, String> {
    let requested = target_repo.map(str::trim).filter(|value| !value.is_empty());
    let Some(requested) = requested else {
        return Ok(resolve_repo_dir());
    };

    if looks_like_explicit_repo_path(requested) {
        let path = crate::utils::format::expand_tilde_path(requested);
        let resolved = if path.is_relative() {
            std::env::current_dir()
                .map_err(|e| format!("cannot resolve repo path '{}': {}", requested, e))?
                .join(path)
        } else {
            path
        };
        let canonical = safe_canonicalize(&resolved);
        let canonical_str = canonical.to_string_lossy().into_owned();
        ensure_git_worktree(&canonical_str)?;
        return Ok(Some(canonical_str));
    }

    resolve_repo_dir_for_id(Some(requested))
}

#[cfg(test)]
mod no_repo_mapping_classification_tests {
    use super::{NO_REPO_MAPPING_ERROR_PREFIX, is_no_repo_mapping_error};

    #[test]
    fn classifies_the_no_mapping_error_as_suppressible() {
        let err = format!(
            "{NO_REPO_MAPPING_ERROR_PREFIX} 'owner/repo'; configure github.repo_dirs.owner/repo in agentdesk config"
        );
        assert!(is_no_repo_mapping_error(&err));
    }

    #[test]
    fn keeps_persistent_misconfiguration_errors_as_real_warns() {
        assert!(!is_no_repo_mapping_error(
            "'/some/dir' is not a git worktree"
        ));
        assert!(!is_no_repo_mapping_error(
            "Configured repo dir '/some/dir' resolves to 'a/b' instead of requested 'c/d'"
        ));
        assert!(!is_no_repo_mapping_error(
            "git rev-parse failed for '/some/dir': boom"
        ));
        assert!(!is_no_repo_mapping_error(
            "cannot resolve repo path 'rel/path': boom"
        ));
    }
}

#[cfg(test)]
#[path = "repo_resolver_snapshot_tests.rs"]
mod snapshot_tests;
