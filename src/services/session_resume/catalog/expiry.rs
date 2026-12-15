use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub(super) fn named_rollout<'a>(
    roots: &[&'a Path],
    suffix: &str,
) -> io::Result<Option<(&'a Path, PathBuf)>> {
    let uncertain = || io::Error::other("rollout inventory ambiguous or unreadable");
    let mut found = None;
    let mut remaining = 65_536_u32;
    for &root in roots {
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            match fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() => {}
                Err(error) if dir == root && error.kind() == io::ErrorKind::NotFound => continue,
                Ok(_) => return Err(uncertain()),
                Err(error) => return Err(error),
            }
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let kind = entry.file_type()?;
                remaining = remaining.checked_sub(1).ok_or_else(uncertain)?;
                if kind.is_symlink() {
                    return Err(uncertain());
                }
                if name.to_str().ok_or_else(uncertain)?.ends_with(suffix) {
                    if !kind.is_file() || found.is_some() {
                        return Err(uncertain());
                    }
                    found = Some((root, entry.path()));
                }
                if kind.is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
    }
    Ok(found)
}
