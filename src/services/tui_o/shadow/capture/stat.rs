#[cfg(unix)]
pub use std::fs::{Metadata, metadata as path, symlink_metadata as link};

#[cfg(unix)]
pub fn file(file: &std::fs::File) -> std::io::Result<Metadata> {
    file.metadata()
}

#[cfg(windows)]
pub use windows::{Metadata, file, link, path};

#[cfg(windows)]
mod windows {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };

    #[derive(Debug, Clone)]
    pub struct Metadata {
        inner: std::fs::Metadata,
        pub(in super::super) identity: (u64, u64),
    }

    impl std::ops::Deref for Metadata {
        type Target = std::fs::Metadata;
        fn deref(&self) -> &Self::Target {
            &self.inner
        }
    }

    pub fn file(file: &File) -> io::Result<Metadata> {
        let info = winapi_util::file::information(file)?;
        let identity = (info.volume_serial_number(), info.file_index());
        if identity == (0, 0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing file identity",
            ));
        }
        Ok(Metadata {
            inner: file.metadata()?,
            identity,
        })
    }

    fn open(path: &Path, flags: u32) -> io::Result<Metadata> {
        file(
            &OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | flags)
                .open(path)?,
        )
    }

    pub fn path(path: impl AsRef<Path>) -> io::Result<Metadata> {
        open(path.as_ref(), 0)
    }

    pub fn link(path: impl AsRef<Path>) -> io::Result<Metadata> {
        open(path.as_ref(), FILE_FLAG_OPEN_REPARSE_POINT)
    }
}
