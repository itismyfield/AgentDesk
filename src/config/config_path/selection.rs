use std::path::{Path, PathBuf};

pub(crate) fn config_file_path(root: &Path) -> PathBuf {
    root.join("config").join("agentdesk.yaml")
}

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
    if let Some(path) = explicit {
        return path;
    }
    let release_root = home.map(|home| home.join(".adk").join("release"));
    runtime_root
        .iter()
        .chain(&cwd)
        .chain(&release_root)
        .map(|root| config_file_path(root))
        .find(|path| path.is_file())
        .unwrap_or_else(|| config_file_path(&runtime_root.unwrap_or_default()))
}
