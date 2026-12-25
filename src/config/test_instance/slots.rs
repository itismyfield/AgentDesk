use std::path::{Path, PathBuf};

pub(crate) const MODE: &str = "test_slot";

pub(crate) fn directory(home: &Path, provider: &str, slot: u64) -> PathBuf {
    home.join(format!(".adk/dev/{provider}-login/slot-{slot}"))
}

#[cfg(unix)]
pub(crate) fn claude_logged_in(config_dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let owned = |path: &Path, directory: bool| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| {
            let kind = if directory {
                meta.is_dir()
            } else {
                meta.is_file() && meta.nlink() == 1 && meta.len() > 0
            };
            kind && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0
        })
    };
    owned(config_dir, true) && owned(&config_dir.join(".credentials.json"), false)
}

#[cfg(unix)]
pub(super) fn codex_logged_in(home: &Path) -> bool {
    use crate::utils::secret_file::private_directory::entry_metadata;
    use std::os::unix::fs::MetadataExt;
    let Ok((directory, auth)) = entry_metadata(&home.join("auth.json")) else {
        return false;
    };
    let uid = unsafe { libc::geteuid() };
    directory.uid() == uid
        && directory.mode() & 0o7777 == 0o700
        && auth.st_uid == uid
        && auth.st_mode & (libc::S_IFMT | 0o7777) == (libc::S_IFREG | 0o600)
        && auth.st_nlink == 1
        && (1..=1024 * 1024).contains(&auth.st_size)
}

#[cfg(unix)]
pub(super) fn codex_executable(path: &Path, home: &Path) -> bool {
    static RELEASE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"\Av?[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z][0-9A-Za-z.+_-]*)?/bin/codex\z",
        )
        .expect("valid standalone release path")
    });
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("codex"))
        && (!path.iter().any(|part| part.eq_ignore_ascii_case(".codex"))
            || path
                .strip_prefix(home.join(".codex/packages/standalone/releases"))
                .ok()
                .and_then(Path::to_str)
                .is_some_and(|part| RELEASE.is_match(part)))
        && crate::utils::secret_file::private_directory::entry_metadata(path).is_ok_and(
            |(_, entry)| {
                entry.st_mode & (libc::S_IFMT | 0o022) == libc::S_IFREG
                    && entry.st_mode & 0o111 != 0
            },
        )
}

#[cfg(not(unix))]
pub(crate) fn claude_logged_in(_: &Path) -> bool {
    false
}

#[cfg(not(unix))]
pub(super) fn codex_logged_in(_: &Path) -> bool {
    false
}

#[cfg(not(unix))]
pub(super) fn codex_executable(_: &Path, _: &Path) -> bool {
    false
}

#[cfg(all(test, unix))]
#[path = "slots_tests.rs"]
mod tests;
