use std::path::Path;

#[cfg(not(windows))]
pub fn fsync_parent_dir(path: &Path) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    std::fs::File::open(parent.unwrap_or_else(|| Path::new(".")))?.sync_all()
}

#[cfg(windows)]
pub fn fsync_parent_dir(_: &Path) -> std::io::Result<()> {
    Ok(())
}

pub const PARENT_DIR_FSYNC_FLUSHES: bool = cfg!(not(windows));
