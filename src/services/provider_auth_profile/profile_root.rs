use super::AuthProfileError;
use std::path::PathBuf;

pub(super) fn home_dir() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        return Some(PathBuf::from(home));
    }
    dirs::home_dir()
}

pub(super) fn resolve(
    managed: Result<Option<PathBuf>, String>,
    home_dir: impl FnOnce() -> Option<PathBuf>,
) -> Result<PathBuf, AuthProfileError> {
    if let Some(root) = managed.map_err(AuthProfileError::Io)? {
        return Ok(root);
    }
    home_dir()
        .map(|home| home.join(".adk").join("profiles"))
        .ok_or(AuthProfileError::UserHomeUnavailable)
}
