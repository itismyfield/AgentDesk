use std::path::Path;

#[cfg(not(windows))]
pub fn fsync_parent_dir(path: &Path) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::File::open(parent)?.sync_all()?;
    #[cfg(test)]
    parent_sync_probe::SYNCED.with_borrow_mut(|synced| {
        if let Some(paths) = synced {
            paths.push(parent.to_owned());
        }
    });
    Ok(())
}

#[cfg(all(test, not(windows)))]
pub mod parent_sync_probe {
    use std::path::PathBuf;
    thread_local! {
        pub static SYNCED: std::cell::RefCell<Option<Vec<PathBuf>>> = const { std::cell::RefCell::new(None) };
    }
}

#[cfg(windows)]
pub fn fsync_parent_dir(_: &Path) -> std::io::Result<()> {
    Ok(())
}

pub const PARENT_DIR_FSYNC_FLUSHES: bool = cfg!(not(windows));
