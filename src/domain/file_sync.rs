use std::path::Path;

#[cfg(all(not(test), not(windows)))]
use std::fs;

#[cfg(not(windows))]
pub fn fsync_parent_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    use parent_sync_probe as fs;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    fs::File::open(parent.unwrap_or_else(|| Path::new(".")))?.sync_all()
}

#[cfg(all(test, not(windows)))]
pub mod parent_sync_probe {
    use std::path::{Path, PathBuf};
    thread_local! {
        pub static SYNCED: std::cell::RefCell<Option<Vec<PathBuf>>> = const { std::cell::RefCell::new(None) };
    }
    pub(crate) struct File(std::fs::File, PathBuf);
    impl File {
        pub(crate) fn open(dir: &Path) -> std::io::Result<Self> {
            Ok(Self(std::fs::File::open(dir)?, dir.to_path_buf()))
        }
        pub(crate) fn sync_all(&self) -> std::io::Result<()> {
            self.0.sync_all()?;
            SYNCED.with(|synced| synced.borrow_mut().as_mut().map(|s| s.push(self.1.clone())));
            Ok(())
        }
    }
}

#[cfg(windows)]
pub fn fsync_parent_dir(_: &Path) -> std::io::Result<()> {
    Ok(())
}

pub const PARENT_DIR_FSYNC_FLUSHES: bool = cfg!(not(windows));
