//! Per-record flock on a `.json.lock` sidecar, so a record's read-modify-write is atomic
//! against a concurrent writer in the same process.

#[cfg(unix)]
use same_file::Handle;
use std::fs;
use std::io;
use std::path::Path;

/// Shared by the delivery record, its reachability ledger and the engine's inject ring.
pub struct DeliveryRecordLock {
    #[cfg(unix)]
    handle: Handle,
    #[cfg(not(unix))]
    _file: fs::File,
}

impl Drop for DeliveryRecordLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // Best effort unlock; closing the fd would release it anyway.
            let _ = unsafe { libc::flock(self.handle.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

pub fn lock_record_path(record_path: &Path) -> Result<DeliveryRecordLock, String> {
    let lock_path = record_path.with_extension("json.lock");
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    {
        lock_sidecar(&lock_path, || {}).map_err(|e| e.to_string())
    }
    #[cfg(not(unix))]
    {
        open_sidecar(&lock_path, true)
            .map(|file| DeliveryRecordLock { _file: file })
            .map_err(|e| e.to_string())
    }
}

fn open_sidecar(lock_path: &Path, create: bool) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .open(lock_path)
}

#[cfg(unix)]
pub(super) fn lock_sidecar(
    lock_path: &Path,
    mut after_open: impl FnMut(),
) -> io::Result<DeliveryRecordLock> {
    use std::os::fd::AsRawFd;

    const MAX_ATTEMPTS: usize = 8;

    for _ in 0..MAX_ATTEMPTS {
        let file = open_sidecar(lock_path, true)?;
        after_open();
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }

        // A waiter can acquire a flock on an inode that has already been unlinked.
        let handle = Handle::from_file(file)?;
        match open_sidecar(lock_path, false).and_then(Handle::from_file) {
            Ok(current) if current == handle => return Ok(DeliveryRecordLock { handle }),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other(format!(
        "record lock sidecar changed during all {MAX_ATTEMPTS} attempts: {}",
        lock_path.display()
    )))
}

/// Opens or creates a lock sidecar, preserving any existing contents.
pub fn open_lock_sidecar(path: &Path) -> Result<fs::File, String> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|error| error.to_string())
}
