use std::path::{Path, PathBuf};

pub(super) const MODE: &str = "test_slot";

pub(super) fn directory(home: &Path, slot: u64) -> PathBuf {
    home.join(format!(".adk/dev/codex-login/slot-{slot}"))
}

#[cfg(unix)]
pub(super) fn logged_in(home: &Path) -> bool {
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
pub(super) fn executable(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("codex"))
        && !path.iter().any(|part| part == ".codex")
        && crate::utils::secret_file::private_directory::entry_metadata(path).is_ok_and(
            |(_, entry)| {
                entry.st_mode & (libc::S_IFMT | 0o022) == libc::S_IFREG
                    && entry.st_mode & 0o111 != 0
            },
        )
}

#[cfg(not(unix))]
pub(super) fn logged_in(_: &Path) -> bool {
    false
}

#[cfg(not(unix))]
pub(super) fn executable(_: &Path) -> bool {
    false
}
