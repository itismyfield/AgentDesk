use std::path::PathBuf;

pub fn current_home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

#[cfg(unix)]
pub fn effective_login() -> Option<(String, String)> {
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::zeroed();
    let mut buffer = vec![0 as libc::c_char; 4096];
    let mut found = std::ptr::null_mut();
    // SAFETY: getpwuid_r writes into `entry` and `buffer`, both sized as passed, and sets `found`.
    let status = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        )
    };
    if status != 0 || found.is_null() {
        return None;
    }
    // SAFETY: a found entry's strings point into `buffer`, which outlives these reads.
    let read = |field: *const libc::c_char| unsafe {
        (!field.is_null()).then(|| {
            std::ffi::CStr::from_ptr(field)
                .to_string_lossy()
                .into_owned()
        })
    };
    // SAFETY: getpwuid_r returned 0 with `found` set, so it filled `entry`.
    let entry = unsafe { entry.assume_init() };
    Some((read(entry.pw_name)?, read(entry.pw_shell)?))
}

pub fn effective_login_user() -> Option<String> {
    #[cfg(unix)]
    return effective_login()
        .map(|(user, _)| user)
        .filter(|user| !user.is_empty());
    #[cfg(not(unix))]
    None
}

pub fn env_first_login_user() -> Option<String> {
    nonempty_env("USER").or_else(effective_login_user)
}

pub fn env_first_login_identity() -> Option<[(&'static str, String); 2]> {
    let user = env_first_login_user()?;
    let logname = nonempty_env("LOGNAME").unwrap_or_else(|| user.clone());
    Some([("USER", user), ("LOGNAME", logname)])
}

fn nonempty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

pub fn env_first_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
        .or_else(current_home_dir)
}

pub fn expand_user_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(stripped) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        let home = current_home_dir()?;
        let stripped = stripped.trim_start_matches(['/', '\\']);
        return Some(home.join(stripped));
    }
    if trimmed == "~" {
        return current_home_dir();
    }
    Some(PathBuf::from(trimmed))
}

#[cfg(test)]
mod tests {
    use super::{current_home_dir, expand_user_path};

    #[test]
    fn test_expand_user_path_keeps_double_slash_under_home() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let home = current_home_dir().unwrap();
        let expanded = expand_user_path("~//agentdesk").unwrap();
        assert!(expanded.starts_with(&home));
        assert!(expanded.ends_with("agentdesk"));
    }
}
