use super::AuthProfileError;
use std::path::PathBuf;

pub(super) fn resolve(
    managed: Result<Option<PathBuf>, String>,
    home_dir: impl FnOnce() -> Option<PathBuf>,
) -> Result<PathBuf, AuthProfileError> {
    if let Some(root) = managed.map_err(AuthProfileError::Io)? {
        return Ok(root);
    }
    #[cfg(any(test, feature = "test-support"))]
    let home_dir = || {
        std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .or_else(home_dir)
    };
    home_dir()
        .map(|home| home.join(".adk").join("profiles"))
        .ok_or(AuthProfileError::UserHomeUnavailable)
}
