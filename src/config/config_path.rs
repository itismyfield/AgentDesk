//! The one resolver for which `agentdesk.yaml` a process reads and writes. The first
//! existing candidate wins; one that then fails to load never hands over to the next.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::{Context, Result};

use super::Config;
use crate::runtime_layout::config_file_path;
#[cfg(test)]
use crate::runtime_layout::legacy_config_file_path;

pub(crate) mod selection;
use selection::{explicit_env, resolve_with, search};

/// Canonical declaration path without consulting process state during instance initialization.
pub(crate) use selection::config_file_path as canonical_config_path;

#[cfg(test)]
const EXPLICIT_ENV: &str = "AGENTDESK_CONFIG";

/// The file `load`, `load_graceful` and the config watcher use: `$AGENTDESK_CONFIG`,
/// the runtime root, the working directory, then `~/.adk/release`.
pub fn resolved_config_path() -> PathBuf {
    // Test builds skip `~/.adk/release` as their runtime root does, so they never read the live config.
    let home = if cfg!(any(test, feature = "test-support")) {
        None
    } else {
        dirs::home_dir()
    };
    resolve_with(
        explicit_env(),
        super::runtime_root(),
        std::env::current_dir().ok(),
        home,
    )
}

/// The config file of `root`. `$AGENTDESK_CONFIG` applies only when `root` is this
/// process's runtime root, so work on another root never reads the process's file.
pub fn config_path_in(root: &Path) -> PathBuf {
    let explicit = explicit_env().filter(|_| super::runtime_root().as_deref() == Some(root));
    search(explicit, &[root.to_path_buf()]).unwrap_or_else(|| config_file_path(root))
}

/// Loads `path`: `Ok(None)` when it is absent, and an error when it exists but fails to
/// load. Some callers poll, so each broken file version is warned about once.
pub fn load_config_file(path: &Path) -> Result<Option<Config>> {
    if !path.is_file() {
        return Ok(None);
    }
    super::load_from_path(path)
        .map(Some)
        .inspect_err(|error| warn_unloadable(path, format_args!("{error:#}")))
}

/// An explicit audit also checks that every TUI channel has a host assignment.
pub fn load_config_file_for_audit(path: &Path) -> Result<Option<Config>> {
    let config = load_config_file(path)?;
    if let Some(config) = &config {
        super::session_hosts::audit_default(config)
            .with_context(|| format!("Invalid config {}", path.display()))?;
    }
    Ok(config)
}

/// One WARN per file version for a resolved config file that failed to load.
pub fn warn_unloadable(path: &Path, error: std::fmt::Arguments<'_>) {
    if first_failure_of_this_version(path) {
        tracing::warn!(
            path = %path.display(),
            "config file failed to load; no other candidate is tried: {error}"
        );
    }
}

fn first_failure_of_this_version(path: &Path) -> bool {
    static WARNED: Mutex<BTreeMap<PathBuf, Option<SystemTime>>> = Mutex::new(BTreeMap::new());
    let modified = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok();
    let mut warned = WARNED.lock().unwrap_or_else(|poison| poison.into_inner());
    warned.insert(path.to_path_buf(), modified) != Some(modified)
}

/// The runtime root's config file (or `$AGENTDESK_CONFIG`) with its path; `None` when
/// it is absent or fails to load.
pub fn load_runtime_config_file() -> Option<(Config, PathBuf)> {
    let path = config_path_in(&super::runtime_root()?);
    let config = load_config_file(&path).ok()??;
    Some((config, path))
}

#[cfg(test)]
#[path = "config_path/tests.rs"]
mod tests;
