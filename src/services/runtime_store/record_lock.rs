use same_file::Handle;
use std::fs;
use std::io;
use std::path::Path;

pub struct DeliveryRecordLock {
    handle: Handle,
}

impl Drop for DeliveryRecordLock {
    fn drop(&mut self) {
        let _ = self.handle.as_file().unlock();
    }
}

pub fn lock_record_path(record_path: &Path) -> Result<DeliveryRecordLock, String> {
    lock_path(&record_path.with_extension("json.lock"))
}

pub(super) fn lock_path(path: &Path) -> Result<DeliveryRecordLock, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    lock_sidecar(path, || {}).map_err(|e| e.to_string())
}

fn open_sidecar(lock_path: &Path, create: bool) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .open(lock_path)
}

pub(super) fn lock_sidecar(
    lock_path: &Path,
    mut after_open: impl FnMut(),
) -> io::Result<DeliveryRecordLock> {
    const MAX_ATTEMPTS: usize = 8;

    for _ in 0..MAX_ATTEMPTS {
        let file = open_sidecar(lock_path, true)?;
        after_open();
        let handle = Handle::from_file(file)?;
        handle.as_file().lock()?;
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
