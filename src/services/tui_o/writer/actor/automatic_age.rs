//! Age is known only from a complete, unchanged transcript at its captured cursor.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::shadow::capture::{FileMatch, Fingerprint, file_match};
use crate::services::tui_o::store::spool::Cursor;

/// Whole-file bound for Codex and per-record bound for Claude.
pub(in crate::services::tui_o::writer) const MAX_BYTES: u64 = 32 << 20;
const MIN_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub(in crate::services::tui_o::writer) enum ClaudeAge {
    Dialogue(SystemTime),
    NoDialogue,
    Unverified,
}

/// Runs on the actor's blocking worker; unknown ages always retain the source.
#[cfg(all(test, unix))]
pub(super) fn last_dialogue(cursor: &Cursor) -> Option<SystemTime> {
    last_dialogue_for(cursor, ShadowProvider::Claude, None)
}

pub(in crate::services::tui_o::writer) fn last_dialogue_for(
    cursor: &Cursor,
    provider: ShadowProvider,
    provider_root: Option<&Path>,
) -> Option<SystemTime> {
    match provider {
        ShadowProvider::Claude => match claude_age(cursor, None) {
            ClaudeAge::Dialogue(last) => Some(last),
            _ => None,
        },
        // Native activity is an upper bound on dialogue; the audit field remains compatible.
        ShadowProvider::Codex if cursor.captured_through <= MAX_BYTES => {
            let (file, before) = open_cursor(cursor)?;
            let mut bytes = Vec::new();
            (&file).take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
            if bytes.len() as u64 != cursor.captured_through
                || bytes.last() != Some(&b'\n')
                || !verified(cursor, &file, &before, Sha256::digest(&bytes))
            {
                return None;
            }
            super::codex_age::last_dialogue(&bytes, &cursor.source, provider_root?)
        }
        _ => None,
    }
}

fn open_cursor(cursor: &Cursor) -> Option<(File, Fingerprint)> {
    let file = File::open(&cursor.source.path).ok()?;
    let before = Fingerprint::of(&file.metadata().ok()?).ok()?;
    (before.len == cursor.captured_through
        && file_match(&cursor.source, (before.dev, before.ino)) != FileMatch::Other)
        .then_some((file, before))
}

fn verified(cursor: &Cursor, file: &File, before: &Fingerprint, digest: impl AsRef<[u8]>) -> bool {
    hex::encode(digest) == cursor.prefix_hash
        && file
            .metadata()
            .and_then(|meta| Fingerprint::of(&meta))
            .ok()
            .as_ref()
            == Some(before)
        && Fingerprint::path(&cursor.source).ok().as_ref() == Some(before)
}

pub(in crate::services::tui_o::writer) fn claude_age(
    cursor: &Cursor,
    expected: Option<&Fingerprint>,
) -> ClaudeAge {
    read_claude_age(cursor, expected).unwrap_or(ClaudeAge::Unverified)
}

fn read_claude_age(cursor: &Cursor, expected: Option<&Fingerprint>) -> Option<ClaudeAge> {
    let (file, before) = open_cursor(cursor)?;
    if expected.is_some_and(|expected| expected != &before) {
        return None;
    }
    let mut reader = BufReader::new((&file).take(cursor.captured_through));
    let mut line = Vec::new();
    let mut hash = Sha256::new();
    let mut consumed = 0;
    let mut last = None;
    // A bad row may hide newer dialogue, so it invalidates the entire age observation.
    while consumed < cursor.captured_through {
        line.clear();
        consumed += (&mut reader)
            .take(MAX_BYTES)
            .read_until(b'\n', &mut line)
            .ok()? as u64;
        hash.update(&line);
        let row: serde_json::Value = serde_json::from_slice(line.strip_suffix(b"\n")?).ok()?;
        if !matches!(
            row.get("type").and_then(|kind| kind.as_str()),
            Some("user" | "assistant")
        ) {
            continue;
        }
        let timestamp = row.get("timestamp")?.as_str()?;
        let timestamp = DateTime::parse_from_rfc3339(timestamp)
            .ok()?
            .with_timezone(&Utc);
        let timestamp = SystemTime::from(timestamp);
        last = last.max(Some(timestamp));
    }
    verified(cursor, &file, &before, hash.finalize())
        .then_some(last.map_or(ClaudeAge::NoDialogue, ClaudeAge::Dialogue))
}

pub(in crate::services::tui_o::writer) fn old_enough(
    last: Option<SystemTime>,
    now: SystemTime,
) -> bool {
    last.is_some_and(|last| now.duration_since(last).is_ok_and(|age| age >= MIN_AGE))
}

#[cfg(all(test, unix))]
#[path = "automatic_age_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "codex_age_tests.rs"]
pub(super) mod codex_tests;
