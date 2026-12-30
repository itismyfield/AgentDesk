use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::Result;

use super::Config;
use super::runtime_root_guard::HomePolicy;
use crate::runtime_layout::config_file_path;

pub(crate) mod selection;
pub use selection::explicit_env;
use selection::resolve_with;

pub(crate) use selection::config_file_path as canonical_config_path;

#[cfg(test)]
const EXPLICIT_ENV: &str = "AGENTDESK_CONFIG";

pub fn resolved_config_path() -> PathBuf {
    resolve_with_policy(
        HomePolicy::current(),
        dirs::home_dir,
        super::runtime_root(),
        std::env::current_dir().ok(),
    )
}

fn resolve_with_policy(
    policy: HomePolicy,
    home: impl FnOnce() -> Option<PathBuf>,
    root: Option<PathBuf>,
    cwd: Option<PathBuf>,
) -> PathBuf {
    resolve_with(
        explicit_env(),
        root,
        cwd,
        policy.allow_config_home.then(home).flatten(),
    )
}

pub fn config_path_in(root: &Path) -> PathBuf {
    let explicit = explicit_env().filter(|_| super::runtime_root().as_deref() == Some(root));
    explicit.unwrap_or_else(|| config_file_path(root))
}

pub fn load_config_file(path: &Path) -> Result<Option<Config>> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => {}
    }
    super::load_from_path(path)
        .map(Some)
        .inspect_err(|error| warn_unloadable(path, format_args!("{error:#}")))
}

pub fn load_agent_setup_config(root: &Path) -> Result<(Config, PathBuf, bool), String> {
    let path = config_path_in(root);
    match load_config_file(&path) {
        Ok(Some(config)) => Ok((config, path, true)),
        Ok(None) => Ok((Config::default(), path, false)),
        Err(error) => Err(format!("load '{}': {error}", path.display())),
    }
}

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

pub fn load_runtime_config_file() -> Option<(Config, PathBuf)> {
    let path = config_path_in(&super::runtime_root()?);
    let config = load_config_file(&path).ok()??;
    Some((config, path))
}

#[cfg(test)]
#[path = "config_path/tests.rs"]
mod tests;
