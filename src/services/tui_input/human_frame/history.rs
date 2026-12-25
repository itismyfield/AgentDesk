//! Identities of frames whose visible bytes are the ordinary user prompt.
use crate::services::tui_o::shadow::capture::{file_identity, stat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub mod v2;

pub const CAPACITY: usize = 4096;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Event {
    key: String,
    row: Option<String>,
    kind: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    id: String,
    provider: String,
    session: String,
    path: PathBuf,
    file: [u64; 2],
    offset: u64,
    author: String,
    hash: String,
    body_hash: String,
    class_hash: String,
    header: String,
    #[serde(default)]
    screen_prefix: String,
    events: Vec<Event>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    append: Option<serde_json::Value>,
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn class_inner(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("<pasted_content id=\"")?;
    let (id, rest) = rest.split_at_checked(4)?;
    id.bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        .then_some(())?;
    rest.strip_prefix("\">\n")?
        .strip_suffix(&format!("\n</pasted_content id=\"{id}\">"))
}

fn class_hashes(text: &str) -> Vec<String> {
    let text = text.trim();
    std::iter::once(hash(text))
        .chain(class_inner(text).map(|inner| hash(inner.trim())))
        .collect()
}

fn file_id(meta: &stat::Metadata) -> [u64; 2] {
    file_identity(meta).into()
}

pub fn validate_prepared_frame(
    owner: (&str, &str, &str),
    path: &Path,
    offset: u64,
    frame: &str,
) -> Result<(), String> {
    v2::validate_prepared_frame(owner, path, offset, frame)
}

pub fn matches_prepared_frame(id: &str, path: &Path, frame: &str) -> bool {
    v2::matches_prepared_frame(id, path, frame)
}

pub fn matches_prepared_frame_at(id: &str, path: &Path, offset: u64, frame: &str) -> bool {
    v2::matches_prepared_frame_at(id, path, offset, frame)
}
