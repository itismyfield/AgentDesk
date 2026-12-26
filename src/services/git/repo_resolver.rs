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

fn load_repo_resolution_config() -> Option<(crate::config::Config, PathBuf)> {
    let config = crate::config::runtime_config_optional()?;
    let base_dir = config
        .runtime_source
        .as_ref()?
        .path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    Some((config, base_dir))
}

fn configured_repo_dir(repo_id: &str) -> Option<String> {
    let (config, base_dir) = load_repo_resolution_config()?;
    let raw = config.github.repo_dirs.get(repo_id)?.trim();
    if raw.is_empty() {
        return None;
    }

    let path = crate::utils::format::expand_tilde_path(raw);
    let resolved = if path.is_relative() {
        base_dir.join(path)
    } else {
        path
    };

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
    resolve_repo_mapping(repo_id, false)
}

pub(crate) fn verified_repo_dir(id: &str) -> bool {
    !id.is_empty()
        && id.trim() == id
        && resolve_repo_mapping(Some(id), true).is_ok_and(|path| path.is_some())
}

pub(super) fn resolve_repo_mapping(
    repo_id: Option<&str>,
    require_origin: bool,
) -> Result<Option<String>, String> {
    let requested = repo_id.map(str::trim).filter(|value| !value.is_empty());
    let Some(requested) = requested else {
        return Ok(resolve_repo_dir());
    };

    if let Some(mapped_dir) = configured_repo_dir(requested) {
        ensure_git_worktree(&mapped_dir)?;
        if let Some(actual_repo_id) = repo_id_for_dir(&mapped_dir) {
            if !actual_repo_id.eq_ignore_ascii_case(requested) {
                return Err(format!(
                    "Configured repo dir '{}' resolves to '{}' instead of requested '{}'",
                    mapped_dir, actual_repo_id, requested
                ));
            }
        } else if require_origin {
            return Ok(None);
        }
        return Ok(Some(mapped_dir));
    }

    if let Some(default_dir) = resolve_repo_dir() {
        if repo_id_for_dir(&default_dir).is_some_and(|id| id.eq_ignore_ascii_case(requested)) {
            return Ok(Some(default_dir));
        }
    }

    Err(format!(
        "{NO_REPO_MAPPING_ERROR_PREFIX} '{}'; configure github.repo_dirs.{} in agentdesk config",
        requested, requested
    ))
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
