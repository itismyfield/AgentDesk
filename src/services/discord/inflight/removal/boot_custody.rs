use super::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
fn revision_index(name: &std::ffi::OsStr) -> Option<u32> {
    name.to_str()?.strip_prefix("rev-")?.parse().ok()
}
pub(super) fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn episode_key(provider: &ProviderKind, ids: [u64; 2], anchorless: Option<Value>) -> Value {
    let [channel_id, anchor_id] = ids;
    let provider = provider.as_str();
    json!({ "provider": provider, "channel_id": channel_id, "anchor_id": anchor_id,
        "anchorless": anchorless })
}
#[cfg(unix)]
#[path = "native_input_custody.rs"]
mod native_input_custody;
#[cfg(unix)]
pub(in crate::services::discord) use native_input_custody::native_activation_custody;
pub fn inflight_runtime_root() -> Option<PathBuf> {
    discord_inflight_root()
}
