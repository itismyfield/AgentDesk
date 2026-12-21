//! Cross-process lock for idempotent Discord thread creation.
//!
//! Unix uses a protected per-euid directory plus `flock`; after acquiring the
//! lock it pins the pathname back to the opened device/inode.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
#[cfg(unix)]
use std::path::{Path, PathBuf};

pub(crate) struct ThreadCreateFileLock {
    pub(crate) file: fs::File,
}

impl Drop for ThreadCreateFileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(unix)]
pub(crate) fn lock_root() -> Result<PathBuf, String> {
    // A fixed OS temp root plus effective UID makes all AgentDesk processes
    // for one Unix account converge even when TMPDIR or AGENTDESK_ROOT_DIR
    // differs. /tmp's sticky bit protects the per-UID directory name.
    let system_temp = fs::canonicalize("/tmp")
        .map_err(|err| format!("resolve canonical system temp directory /tmp: {err}"))?;
    Ok(
        system_temp.join(format!("agentdesk-thread-create-locks-{}", unsafe {
            libc::geteuid()
        })),
    )
}

#[cfg(unix)]
fn verify_secure_lock_directory(root: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(root).map_err(|err| {
        format!(
            "inspect thread-create lock directory {}: {err}",
            root.display()
        )
    })?;
    let expected_uid = unsafe { libc::geteuid() };
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || metadata.uid() != expected_uid
        || metadata.mode() & 0o777 != 0o700
    {
        return Err(format!(
            "thread-create lock directory {} must be a non-symlink directory owned by uid {expected_uid} with mode 0700",
            root.display()
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn ensure_secure_lock_directory(root: &Path) -> Result<(), String> {
    match fs::DirBuilder::new().mode(0o700).create(root) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(err) => {
            return Err(format!(
                "create thread-create lock directory {}: {err}",
                root.display()
            ));
        }
    }
    verify_secure_lock_directory(root)
}

#[cfg(unix)]
pub(crate) fn lock_path(lock_name: &str) -> Result<PathBuf, String> {
    let root = lock_root()?;
    ensure_secure_lock_directory(&root)?;
    Ok(root.join(format!("{lock_name}.lock")))
}

#[cfg(unix)]
fn verify_locked_path_identity(path: &Path, file: &fs::File) -> Result<(), String> {
    let path_metadata = fs::symlink_metadata(path)
        .map_err(|err| format!("inspect thread-create lock {}: {err}", path.display()))?;
    let file_metadata = file.metadata().map_err(|err| {
        format!(
            "inspect opened thread-create lock {}: {err}",
            path.display()
        )
    })?;
    let expected_uid = unsafe { libc::geteuid() };
    if path_metadata.file_type().is_symlink()
        || !path_metadata.is_file()
        || !file_metadata.is_file()
        || file_metadata.uid() != expected_uid
        || file_metadata.mode() & 0o777 != 0o600
        || path_metadata.dev() != file_metadata.dev()
        || path_metadata.ino() != file_metadata.ino()
    {
        return Err(format!(
            "thread-create lock {} must remain the opened regular file owned by uid {expected_uid} with mode 0600",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn acquire(lock_name: &str) -> Result<ThreadCreateFileLock, String> {
    let path = lock_path(lock_name)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|err| format!("open thread-create lock {}: {err}", path.display()))?;
    file.lock()
        .map_err(|err| format!("lock thread-create key {}: {err}", path.display()))?;

    // The 0700, current-euid-owned parent excludes other Unix principals. Pin
    // the post-lock pathname to the opened object so a temp cleaner or a race
    // before flock cannot leave this process locking an unlinked old inode.
    verify_locked_path_identity(&path, &file)?;
    Ok(ThreadCreateFileLock { file })
}

#[cfg(windows)]
pub(crate) fn acquire(lock_name: &str) -> Result<ThreadCreateFileLock, String> {
    let root = dirs::home_dir()
        .ok_or("resolve user profile for thread-create lock")?
        .join(".agentdesk-thread-create-locks");
    let path = root.join(format!("{lock_name}.lock"));
    fs::create_dir_all(&root)
        .and_then(|()| {
            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(false).open(&path)
        })
        .and_then(|file| file.lock().map(|()| ThreadCreateFileLock { file }))
        .map_err(|err| format!("lock thread-create key {}: {err}", path.display()))
}

#[cfg(all(test, unix))]
mod unix_identity_tests {
    use std::fs;
    use std::os::unix::fs::OpenOptionsExt as _;

    use super::verify_locked_path_identity;

    #[test]
    fn locked_handle_rejects_replaced_path_inode() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("lock");
        let displaced = temp.path().join("displaced");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        file.lock().unwrap();
        fs::rename(&path, &displaced).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();

        assert!(
            verify_locked_path_identity(&path, &file).is_err(),
            "a lock on the displaced inode must not authenticate its replacement"
        );
    }
}
