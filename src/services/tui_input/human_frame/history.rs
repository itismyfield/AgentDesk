use crate::services::tui_o::shadow::capture::{file_identity, stat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

pub mod v2;

pub const CAPACITY: usize = 4096;

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub fn transcript_frame<'a>(provider: &str, frame: &'a str) -> std::borrow::Cow<'a, str> {
    if provider == "claude" && frame.contains('\t') {
        frame.replace('\t', "    ").into()
    } else {
        frame.into()
    }
}

pub fn submitted_frame<'a>(provider: &str, frame: &'a str) -> std::borrow::Cow<'a, str> {
    let frame = match provider {
        "codex" => frame.trim(),
        "claude" => frame.strip_suffix('\n').unwrap_or(frame),
        _ => frame,
    };
    transcript_frame(provider, frame)
}

pub fn frame_digests(frame: &str) -> ([u8; 32], String) {
    (Sha256::digest(frame).into(), hash(frame.trim()))
}

pub fn receipt_hashes(text: &str, normalize: fn(&str) -> &str) -> Vec<String> {
    use crate::services::claude_tui::busy_inject::pasted_inner;
    let text = normalize(text);
    std::iter::once(hash(text))
        .chain(pasted_inner(text).map(|inner| hash(normalize(inner))))
        .collect()
}

fn file_id(meta: &stat::Metadata) -> [u64; 2] {
    file_identity(meta).into()
}

pub use v2::validate_prepared_frame;
