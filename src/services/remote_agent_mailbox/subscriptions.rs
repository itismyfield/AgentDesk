use std::fs;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct Subscription {
    pub id: String,
    pub peer_identity: String,
    pub home_node: String,
    pub url: String,
    pub secret: String,
    pub token: String,
    pub previous_secret: Option<String>,
    pub rotation_until: i64,
    pub verified_at: i64,
    pub expires_at: i64,
}

fn path(identity: &str) -> io::Result<PathBuf> {
    if identity.len() != 64 || !identity.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid mailbox identity"));
    }
    let root = crate::config::runtime_root()
        .ok_or_else(|| io::Error::other("mailbox home unavailable"))?;
    let dir = root.join("remote_agent_subscriptions");
    match fs::symlink_metadata(&dir) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(io::Error::other(
                "mailbox subscription directory is not a directory",
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(dir.join(format!("{identity}.json")))
}

pub fn load(identity: &str, home: &str) -> io::Result<Option<Subscription>> {
    let path = path(identity)?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || metadata.len() > 16_384 {
        return Err(io::Error::other("invalid mailbox subscription file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("mailbox subscription file is not private"));
        }
    }
    let stored: Option<Subscription> =
        serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)?;
    Ok(stored.filter(|subscription| {
        subscription.peer_identity == identity
            && subscription.home_node == home
            && subscription.expires_at > chrono::Utc::now().timestamp()
    }))
}

pub fn store(identity: &str, subscription: Option<&Subscription>) -> io::Result<()> {
    let path = path(identity)?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("invalid mailbox path"))?;
    fs::create_dir_all(parent)?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    crate::utils::secret_file::write_secret_file(
        temp.path(),
        serde_json::to_vec(&subscription).map_err(io::Error::other)?,
    )?;
    temp.persist(&path).map_err(|error| error.error)?;
    crate::domain::file_sync::fsync_parent_dir(&path)
}
