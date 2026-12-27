use sha2::{Digest, Sha256};

use crate::db::normalized_opt;
use crate::utils::format::safe_prefix;

const USER_DERIVED_PREVIEW_CHARS: usize = 240;

const TRUNCATION_MARKER: &str = "...[truncated by retention policy]";

pub(super) fn apply_byte_cap(body: &mut Option<String>, cap: usize) -> bool {
    let Some(body) = body.as_mut().filter(|text| text.len() > cap) else {
        return false;
    };
    let prefix = safe_prefix(body, cap.saturating_sub(TRUNCATION_MARKER.len()));
    *body = format!("{prefix}{TRUNCATION_MARKER}");
    true
}

pub(super) fn sha256_hex(content: &str) -> String {
    hex::encode(Sha256::digest(content.as_bytes()))
}

pub(super) fn redacted_preview(content: &str) -> Option<String> {
    let content = content.trim();
    if content.is_empty() {
        return None;
    }
    match content.char_indices().nth(USER_DERIVED_PREVIEW_CHARS) {
        Some((end, _)) => Some(format!("{}...", &content[..end])),
        None => Some(content.to_owned()),
    }
}

pub(super) fn normalized_opt_owned(value: Option<String>) -> Option<String> {
    normalized_opt(value.as_deref())
}

pub(super) fn usize_to_i64(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
