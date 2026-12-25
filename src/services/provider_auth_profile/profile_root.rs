use super::{
    AuthProfileError, DEFAULT_PROFILE_ID, ManagedHomeValidationMode, ProviderKind,
    validate_managed_profile_home,
};
use std::path::{Path, PathBuf};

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

pub fn codex_profile_for_sessions(root: &Path) -> Option<String> {
    let home = root.parent()?;
    if !root.is_absolute() || root.file_name()? != "sessions" {
        return None;
    }
    if crate::runtime_layout::expand_user_path("~/.codex").as_deref() == Some(home) {
        return Some(DEFAULT_PROFILE_ID.to_owned());
    }
    let profile = home.file_name()?.to_str()?;
    validate_managed_profile_home(
        &ProviderKind::Codex,
        profile,
        home,
        ManagedHomeValidationMode::Existing,
    )
    .ok()?;
    Some(profile.to_owned())
}
