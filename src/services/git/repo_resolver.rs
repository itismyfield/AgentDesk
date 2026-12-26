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

#[derive(Debug)]
pub enum RepoDirError {
    NoMapping(String),
    Invalid(String),
}

impl From<String> for RepoDirError {
    fn from(detail: String) -> Self {
        Self::Invalid(detail)
    }
}

impl std::fmt::Display for RepoDirError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::NoMapping(detail) | Self::Invalid(detail)) = self;
        f.write_str(detail)
    }
}

pub(crate) fn verified_repo_dir(id: &str) -> bool {
    !id.is_empty()
        && id.trim() == id
        && resolve_repo_mapping(Some(id), true).is_ok_and(|path| path.is_some())
}

fn resolve_repo_mapping(
    repo_id: Option<&str>,
    require_origin: bool,
) -> Result<Option<String>, RepoDirError> {
    let requested = repo_id.map(str::trim).filter(|value| !value.is_empty());
    let Some(requested) = requested else {
        return Ok(resolve_repo_dir());
    };

    if let Some(mapped_dir) = configured_repo_dir(requested) {
        ensure_git_worktree(&mapped_dir)?;
        if let Some(actual_repo_id) = repo_id_for_dir(&mapped_dir) {
            if actual_repo_id != requested {
                return Err(format!(
                    "Configured repo dir '{}' resolves to '{}' instead of requested '{}'",
                    mapped_dir, actual_repo_id, requested
                )
                .into());
            }
        } else if require_origin {
            return Ok(None);
        }
        return Ok(Some(mapped_dir));
    }

    if let Some(default_dir) = resolve_repo_dir() {
        if repo_id_for_dir(&default_dir).as_deref() == Some(requested) {
            return Ok(Some(default_dir));
        }
    }

    Err(RepoDirError::NoMapping(format!(
        "No local repo mapping for '{requested}'; configure github.repo_dirs.{requested} in agentdesk config"
    )))
}

pub fn resolve_repo_dir_for_target(
    target_repo: Option<&str>,
) -> Result<Option<String>, RepoDirError> {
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

    resolve_repo_mapping(Some(requested), false)
}

#[cfg(test)]
#[path = "repo_resolver_snapshot_tests.rs"]
mod snapshot_tests;
