//! Record-only output from a single admitted Antigravity child.

use std::fs::{self, DirBuilder};
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::domain::file_sync::fsync_parent_dir;

use super::{STORE_DIR_NAME, durable};

#[cfg(any(test, feature = "test-support"))]
mod fixture;
pub(crate) mod replay;
#[cfg(any(test, feature = "test-support"))]
pub use fixture::{AgyReservation, AgySpool};
pub use replay::AgyTarget;

pub(crate) const SEGMENT: &str = "0000.jsonl";
pub(crate) const CHECKPOINT: &str = "committed.json";
const AGY_DIR: &str = "agy";
const VERSION_DIR: &str = "v1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImessageSource(String, bool);

impl ImessageSource {
    pub fn from_guid(guid: &str) -> Option<Self> {
        if guid.is_empty()
            || guid.len() > 256
            || guid.trim() != guid
            || guid.chars().any(char::is_control)
        {
            return None;
        }
        let mut digest = Sha256::new();
        digest.update(b"agentdesk:agy:imessage-http:v1\0");
        digest.update(guid.as_bytes());
        Some(Self(format!("{:x}", digest.finalize()), false))
    }

    pub fn from_card(origin: &str) -> Option<Self> {
        let parts: Vec<_> = origin.split(':').collect();
        let ["a2ui", token, rev, index] = parts.as_slice() else {
            return None;
        };
        if token.len() != 32
            || !token.bytes().all(|b| b.is_ascii_hexdigit())
            || rev.strip_prefix('r')?.parse::<u64>().ok()? == 0
        {
            return None;
        }
        index.parse::<usize>().ok()?;
        let mut digest = Sha256::new();
        digest.update(b"agentdesk:agy:a2ui-card:v1\0");
        digest.update(origin.as_bytes());
        Some(Self(format!("{:x}", digest.finalize()), true))
    }

    pub fn digest(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Failure {
    Preparation,
    Spawn,
    Child,
    Protocol,
    Cancelled,
}

/// A readable AGY namespace, with no other entries alongside it, leaves room for a pane init.
pub(super) fn is_spool_only(channel: &Path) -> bool {
    fs::symlink_metadata(channel).is_ok_and(|metadata| metadata.is_dir())
        && has_only_dir(channel, AGY_DIR).unwrap_or(false)
        && is_legacy_namespace(&channel.join(AGY_DIR))
}

pub(super) fn is_legacy_namespace(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == AGY_DIR)
        && fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
        && has_only_dir(path, VERSION_DIR).unwrap_or(false)
        && fs::read_dir(path.join(VERSION_DIR)).is_ok_and(|mut entries| entries.all(|e| e.is_ok()))
}

fn has_only_dir(path: &Path, name: &str) -> io::Result<bool> {
    let mut entries = fs::read_dir(path)?;
    let Some(entry) = entries.next().transpose()? else {
        return Ok(false);
    };
    Ok(entry.file_name() == name && entry.file_type()?.is_dir() && entries.next().is_none())
}

fn ensure_version_dir(root: &Path, destination_id: u64) -> io::Result<PathBuf> {
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(io::Error::other(
            "agy spool runtime root is not a directory",
        ));
    }
    let store = root.join(STORE_DIR_NAME);
    durable::ensure_dir(&store)?;
    let destination = store.join(destination_id.to_string());
    durable::ensure_dir(&destination)?;
    let agy = destination.join(AGY_DIR);
    private_dir(&agy, true)?;
    let version = agy.join(VERSION_DIR);
    private_dir(&version, true)?;

    Ok(version)
}

fn private_dir(path: &Path, may_exist: bool) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(path) {
        Err(err) if may_exist && err.kind() == io::ErrorKind::AlreadyExists => {}
        other => other?,
    }
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::mode(&metadata) & 0o077 != 0
        || std::os::unix::fs::MetadataExt::uid(&metadata) != unsafe { libc::geteuid() }
    {
        return Err(io::Error::other("agy spool directory is not private"));
    }
    if !metadata.is_dir() {
        return Err(io::Error::other("agy spool path is not a directory"));
    }
    fsync_parent_dir(path)
}
