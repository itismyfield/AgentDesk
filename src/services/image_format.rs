use std::path::{Component, Path, PathBuf};

fn resolve_image_path(path: &Path) -> Option<PathBuf> {
    let mut tail = Vec::new();
    let mut prefix = path;
    loop {
        match prefix.canonicalize() {
            Ok(mut resolved) => {
                for part in tail.into_iter().rev() {
                    match part {
                        Component::ParentDir => {
                            resolved.pop();
                        }
                        Component::Normal(name) => resolved.push(name),
                        _ => {}
                    }
                }
                return Some(resolved);
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && prefix
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                tail.push(prefix.components().next_back()?);
                prefix = prefix.parent()?;
            }
            Err(_) => return None,
        }
    }
}

pub fn is_private_image(root: &Path, path: &Path) -> bool {
    if !path.is_absolute() {
        return true;
    }
    let (Some(private), Some(path)) = (
        resolve_image_path(&crate::runtime_layout::private_images_dir(root)),
        resolve_image_path(path),
    ) else {
        return true;
    };
    if path.starts_with(&private) {
        return true;
    }
    #[cfg(any(windows, target_os = "macos"))]
    if path
        .ancestors()
        .any(|part| same_file::is_same_file(part, &private).unwrap_or(false))
    {
        return true;
    }
    false
}

pub use crate::domain::outbound::outbox::MAX_IMAGE_BYTES;

pub fn is_user_upload(root: &Path, channel: u64, path: &Path) -> bool {
    let Ok(path) = path.canonicalize() else {
        return false;
    };
    let is_store = |dir: Option<&Path>, store: &Path| {
        let store = root.join("runtime").join(store).canonicalize();
        store.is_ok_and(|store| dir == Some(store.as_path()))
    };
    let name = |path: Option<&Path>| Some(path?.file_name()?.to_str()?.to_owned());
    let channel = channel.to_string();
    let dir = path.parent();
    is_store(dir, &Path::new("discord_uploads").join(&channel))
        || is_store(
            dir.and_then(Path::parent),
            Path::new("portable_attachments"),
        ) && name(dir).is_some_and(|bundle| bundle.starts_with("bundle-"))
            && name(Some(&path))
                .is_some_and(|name| name.split_once('-').is_some_and(|(id, _)| id == channel))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejected {
    Size,
    Magic,
}

pub fn extension_matches(filename: &str, content_type: &str) -> bool {
    let extension = filename
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, extension)| extension)
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        (extension.as_str(), content_type),
        ("png", "image/png")
            | ("jpg" | "jpeg", "image/jpeg")
            | ("gif", "image/gif")
            | ("webp", "image/webp")
    )
}

pub fn encoded_fits(encoded_len: usize) -> bool {
    encoded_len <= MAX_IMAGE_BYTES.div_ceil(3) * 4
}

pub fn check_bytes(content_type: &str, data: &[u8]) -> Result<(), Rejected> {
    if !(1..=MAX_IMAGE_BYTES).contains(&data.len()) {
        return Err(Rejected::Size);
    }
    let matches_magic = match content_type {
        "image/png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => data.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"),
        "image/webp" => data.starts_with(b"RIFF") && data.get(8..12) == Some(&b"WEBP"[..]),
        _ => false,
    };
    matches_magic.then_some(()).ok_or(Rejected::Magic)
}
