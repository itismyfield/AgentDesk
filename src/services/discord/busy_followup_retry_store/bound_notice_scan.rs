//! Whether any input of a channel still binds a given notice card.
#![cfg_attr(not(test), allow(dead_code))]
use std::fs;

use super::{locked_root, read_source_in_root, refused};
use crate::services::provider::ProviderKind;

/// `Ok(true)` when an input record binds `message_id` as its notice. A missing channel directory
/// is absence; an unreadable directory or record is `Err`, never absence.
pub(in crate::services::discord) fn notice_bound_in_channel_checked(
    provider: &ProviderKind,
    channel_id: u64,
    message_id: u64,
) -> Result<bool, String> {
    let (root, _guard) = locked_root()?;
    let channel = root.join(provider.as_str()).join(channel_id.to_string());
    let entries = match fs::read_dir(&channel) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    for entry in entries {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Some(user_msg_id) = path.file_stem().and_then(|s| s.to_str()?.parse().ok()) else {
            continue;
        };
        let read = read_source_in_root(&root, provider, channel_id, user_msg_id);
        if refused(read)?.is_some_and(|b| b.notice_bound && b.notice_message_id == message_id) {
            return Ok(true);
        }
    }
    Ok(false)
}
