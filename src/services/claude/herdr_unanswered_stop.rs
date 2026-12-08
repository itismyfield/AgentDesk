//! A Herdr Claude turn a delivered stop met before any reply: Claude Code puts the input back in
//! the composer and records no interrupt marker, so the turn's own records never end it.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::time::Duration;

use crate::services::provider::cancel_token_claude_interrupt::HerdrInterruptState;

/// How long after its Escape an unanswered turn is read as stopped; a reply in the window keeps it.
pub const QUIET: Duration = Duration::from_secs(10);

/// The turn's first own record and the prompt it recorded, when nothing answered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unanswered {
    pub start: u64,
    pub prompt: Option<String>,
}

/// From the first record stamped at or after the input to `len`: the turn while it holds at most
/// its own prompt and no reply, tool, result, interrupt or second prompt. A torn record is none.
pub fn read(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
) -> Option<Unanswered> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut reader = BufReader::new(file.take(len));
    let (mut line, mut offset, mut turn) = (Vec::new(), 0u64, None::<Unanswered>);
    while offset < len {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).ok()?;
        if read == 0 || line.last() != Some(&b'\n') {
            return None;
        }
        let at = offset;
        offset += read as u64;
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line) else {
            if turn.is_some() && !line.trim_ascii().is_empty() {
                return None;
            }
            continue;
        };
        if turn.is_none() {
            let stamped = record.get("timestamp").and_then(serde_json::Value::as_str);
            let own = stamped
                .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
                .is_some_and(|stamp| stamp >= submitted_at);
            if !own {
                continue;
            }
            turn = Some(Unanswered {
                start: at,
                prompt: None,
            });
        }
        let turn = turn.as_mut()?;
        if !quiet_record(&record, &mut turn.prompt)? {
            return None;
        }
    }
    turn
}

/// `Some(true)` for a record that leaves the turn unanswered; a first prompt is kept in `prompt`.
fn quiet_record(record: &serde_json::Value, prompt: &mut Option<String>) -> Option<bool> {
    let kind = record.get("type").and_then(serde_json::Value::as_str);
    match kind {
        Some("assistant" | "result") => Some(false),
        Some("system") => {
            Some(record.get("subtype").and_then(serde_json::Value::as_str) != Some("turn_duration"))
        }
        Some("user") => {
            let meta = record.get("isMeta").and_then(serde_json::Value::as_bool) == Some(true);
            if meta || crate::services::tui_prompt_dedupe::is_claude_compact_summary(record) {
                return Some(true);
            }
            let text = prompt_text(record)?;
            let marker = crate::services::tui_turn_state::envelope_is_turn_end_terminator(
                &crate::services::provider::ProviderKind::Claude,
                record,
            );
            if marker || prompt.is_some() {
                return Some(false);
            }
            *prompt = Some(text);
            Some(true)
        }
        _ => Some(true),
    }
}

/// A user record's typed text; a tool result is no prompt and reads as `None`.
fn prompt_text(record: &serde_json::Value) -> Option<String> {
    match record.pointer("/message/content")? {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Array(blocks) => {
            let text = |block: &serde_json::Value| block.get("type") == Some(&"text".into());
            if !blocks.iter().all(text) {
                return None;
            }
            let texts = blocks
                .iter()
                .filter_map(|block| block.get("text")?.as_str());
            Some(texts.collect::<Vec<_>>().join("\n"))
        }
        _ => None,
    }
}

/// Whether this turn's stop Escape left at least [`QUIET`] ago and the transcript, read whole to
/// `read_to`, still holds the turn unanswered from `start`.
pub fn settles(state: &HerdrInterruptState, transcript: &str, start: u64, read_to: u64) -> bool {
    let sent = state.stop_sent.get();
    if !sent.is_some_and(|sent| sent.elapsed() >= QUIET) {
        return false;
    }
    let Some(submitted_at) = state.turn_start.get().and_then(|turn| turn.submitted_at) else {
        return false;
    };
    let Ok(mut file) = std::fs::File::open(transcript) else {
        return false;
    };
    let len = file.metadata().map(|meta| meta.len()).ok();
    len == Some(read_to)
        && read(&mut file, submitted_at, read_to).is_some_and(|turn| turn.start == start)
}

/// Text as the composer shows it back: line endings and trailing blanks never decide a match.
pub fn normalized(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    lines.join("\n").trim_matches('\n').to_owned()
}
