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

#[cfg(windows)]
pub fn rename_write_through(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    fn wide(path: &Path) -> std::io::Result<Vec<u16>> {
        let name = path
            .file_name()
            .ok_or_else(|| std::io::Error::other("missing publication name"))?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let absolute = std::fs::canonicalize(parent)?.join(name);
        let mut units: Vec<u16> = absolute.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(std::io::Error::other("publication path contains a NUL"));
        }
        units.push(0);
        Ok(units)
    }

    let (from, to) = (wide(from)?, wide(to)?);
    if unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
