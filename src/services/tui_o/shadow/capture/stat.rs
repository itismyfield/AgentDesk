#[cfg(unix)]
pub use std::fs::{Metadata, metadata as path, symlink_metadata as link};

#[cfg(unix)]
pub fn file(file: &std::fs::File) -> std::io::Result<Metadata> {
    file.metadata()
}

#[cfg(windows)]
pub use crate::services::platform::windows_file_stat::{Metadata, file, link, path};
