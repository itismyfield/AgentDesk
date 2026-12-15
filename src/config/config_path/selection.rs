//! File selection shared by the daemon and the deployment preflight tool.

use std::path::{Path, PathBuf};

pub(crate) fn config_file_path(root: &Path) -> PathBuf {
    root.join("config").join("agentdesk.yaml")
}

/// `$AGENTDESK_CONFIG` selects an explicit config path before the normal root search.
/// An unset or empty value leaves the normal search in effect.
pub(super) fn explicit_env() -> Option<PathBuf> {
    std::env::var_os("AGENTDESK_CONFIG")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub(super) fn resolve_with(
    explicit: Option<PathBuf>,
    runtime_root: Option<PathBuf>,
    cwd: Option<PathBuf>,
    home: Option<PathBuf>,
) -> PathBuf {
    let release_root = home.map(|home| home.join(".adk").join("release"));
    let roots: Vec<PathBuf> = [runtime_root.clone(), cwd, release_root]
        .into_iter()
        .flatten()
        .collect();
    search(explicit, &roots).unwrap_or_else(|| match runtime_root {
        Some(root) => config_file_path(&root),
        None => config_file_path(Path::new("")),
    })
}

pub(super) fn search(explicit: Option<PathBuf>, roots: &[PathBuf]) -> Option<PathBuf> {
    explicit.or_else(|| {
        roots
            .iter()
            .map(|root| config_file_path(root))
            .find(|path| path.is_file())
    })
}
