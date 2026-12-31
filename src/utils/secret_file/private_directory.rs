#![cfg(unix)]
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Component, Path};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum StoreError {
    Open,
    Read,
    Permissions,
}
pub struct PrivateDirectory {
    directory: File,
}

fn open_at(parent: i32, name: &CString, flags: i32) -> io::Result<File> {
    // SAFETY: CString is terminated; mode is provided for O_CREAT; successful fd is adopted once.
    let fd = unsafe {
        libc::openat(
            parent,
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is newly opened and ownership transfers into File.
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn name(value: &str) -> Result<CString, StoreError> {
    if value.is_empty() || value.contains('/') || value == "." || value == ".." {
        return Err(StoreError::Open);
    }
    CString::new(value).map_err(|_| StoreError::Open)
}
pub fn private_file(file: &File) -> Result<(), StoreError> {
    let meta = file.metadata().map_err(|_| StoreError::Read)?;
    // SAFETY: geteuid has no preconditions.
    if !meta.is_file()
        || meta.mode() & 0o777 != 0o600
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::geteuid() }
    {
        return Err(StoreError::Permissions);
    }
    Ok(())
}
fn directory_handle(path: &Path) -> Result<File, StoreError> {
    if !path.is_absolute() {
        return Err(StoreError::Open);
    }
    let mut directory = File::open("/").map_err(|_| StoreError::Open)?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                let part = CString::new(part.as_bytes()).map_err(|_| StoreError::Open)?;
                directory = open_at(
                    directory.as_raw_fd(),
                    &part,
                    libc::O_RDONLY | libc::O_DIRECTORY,
                )
                .map_err(|_| StoreError::Open)?;
            }
            _ => return Err(StoreError::Open),
        }
    }
    Ok(directory)
}

pub(crate) fn entry_metadata(path: &Path) -> Result<(std::fs::Metadata, libc::stat), StoreError> {
    let directory = directory_handle(path.parent().ok_or(StoreError::Open)?)?;
    let leaf = path.file_name().ok_or(StoreError::Open)?;
    let leaf = CString::new(leaf.as_bytes()).map_err(|_| StoreError::Open)?;
    let mut stat = std::mem::MaybeUninit::uninit();
    let result = unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            leaf.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        return Err(StoreError::Read);
    }
    Ok((
        directory.metadata().map_err(|_| StoreError::Read)?,
        unsafe { stat.assume_init() },
    ))
}

impl PrivateDirectory {
    pub(crate) fn create_new(&self, filename: &str) -> Result<File, StoreError> {
        open_at(
            self.directory.as_raw_fd(),
            &name(filename)?,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        )
        .map_err(|_| StoreError::Open)
    }
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let directory = directory_handle(path)?;
        let meta = directory.metadata().map_err(|_| StoreError::Read)?;
        // SAFETY: geteuid has no preconditions.
        if meta.mode() & 0o777 != 0o700 || meta.uid() != unsafe { libc::geteuid() } {
            return Err(StoreError::Permissions);
        }
        Ok(Self { directory })
    }
    pub fn lock(&self, filename: &str, wait: Duration) -> Result<File, StoreError> {
        let name = name(filename)?;
        let parent = self.directory.as_raw_fd();
        let file = open_at(
            parent,
            &name,
            libc::O_RDWR | libc::O_CREAT | libc::O_NONBLOCK,
        )
        .map_err(|_| StoreError::Open)?;
        private_file(&file)?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    let remaining = wait.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        return Err(StoreError::Open);
                    }
                    std::thread::park_timeout(remaining.min(Duration::from_millis(20)));
                    if start.elapsed() >= wait {
                        return Err(StoreError::Open);
                    }
                }
                Err(_) => return Err(StoreError::Open),
            }
        }
        private_file(&file)?;
        let current = open_at(parent, &name, libc::O_RDWR | libc::O_NONBLOCK)
            .map_err(|_| StoreError::Open)?;
        private_file(&current)?;
        let held = file.metadata().map_err(|_| StoreError::Read)?;
        let entry = current.metadata().map_err(|_| StoreError::Read)?;
        if (held.dev(), held.ino()) != (entry.dev(), entry.ino()) {
            return Err(StoreError::Permissions);
        }
        Ok(file)
    }
    pub fn read(&self, filename: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let file = match open_at(
            self.directory.as_raw_fd(),
            &name(filename)?,
            libc::O_RDONLY | libc::O_NONBLOCK,
        ) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(StoreError::Open),
        };
        private_file(&file)?;
        let mut bytes = Vec::new();
        file.take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| StoreError::Read)?;
        if bytes.len() > 65536 {
            return Err(StoreError::Read);
        }
        Ok(Some(bytes))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    fn directory() -> (tempfile::TempDir, PrivateDirectory) {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = PrivateDirectory::open(&temp.path().canonicalize().unwrap()).unwrap();
        (temp, dir)
    }
    #[test]
    fn symlink_permissions_and_second_owner_are_rejected() {
        let (temp, dir) = directory();
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), temp.path().join("link")).unwrap();
        assert!(PrivateDirectory::open(&temp.path().join("link")).is_err());
        std::os::unix::fs::symlink(other.path().join("outside"), temp.path().join("token"))
            .unwrap();
        assert!(dir.read("token").is_err());
        std::fs::remove_file(temp.path().join("token")).unwrap();
        std::fs::write(temp.path().join("token"), b"new").unwrap();
        assert!(!other.path().join("outside").exists());
        let _lock = dir.lock("owner", Duration::ZERO).unwrap();
        assert!(dir.lock("owner", Duration::ZERO).is_err());
        std::fs::set_permissions(
            temp.path().join("token"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(dir.read("token").is_err());
    }
}
