//! A `test_slot` Claude login keeps its OAuth file in `~/.adk/dev/claude-login/slot-N`,
//! for hosts without a Keychain; the operating `~/.claude` is never bound or read.

use std::path::{Path, PathBuf};

pub(crate) const MODE: &str = "test_slot";

pub(crate) fn directory(home: &Path, slot: u64) -> PathBuf {
    home.join(format!(".adk/dev/claude-login/slot-{slot}"))
}

/// Inspects metadata only; the credential bytes are never opened.
#[cfg(unix)]
pub(crate) fn logged_in(config_dir: &Path) -> bool {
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

#[cfg(not(unix))]
pub(crate) fn logged_in(_config_dir: &Path) -> bool {
    false
}

#[cfg(all(test, unix))]
#[path = "claude_slot_tests.rs"]
mod tests;
