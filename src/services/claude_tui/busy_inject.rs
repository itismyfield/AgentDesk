mod receipt;

pub use receipt::{exact as exact_receipt, pasted_inner};
#[cfg(test)]
mod receipt_interleave_tests;
pub(crate) mod screen;
#[cfg(test)]
mod screen_tests;

use crate::services::tui_input::human_frame::history;
use std::io::{BufRead, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

pub use crate::services::tui_input::busy_inject::MAX_INPUT_BYTES;

/// Why nothing reached the pane; the caller may queue the input instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Veto {
    InvalidInput,
    LockContended,
    PaneUnavailable,
    Modal,
    NotBusy,
    TranscriptUnavailable,
    LoadFailed,
    /// The pane is in copy mode, where Enter copies instead of submitting.
    CopyMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptError {
    ContaminatedSubmit,
    NotObserved,
}

impl ReceiptError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::ContaminatedSubmit => "contaminated_submit",
            Self::NotObserved => "not_observed",
        }
    }
}

pub use crate::services::tui_input::busy_inject::{TIMING, Timing};
pub struct Request<'a> {
    pub session: &'a str,
    pub transcript: &'a Path,
    pub source: &'a str,
    pub author: &'a str,
    /// The author's name as Discord shows it.
    pub name: &'a str,
    pub nonce: &'a str,
    pub text: &'a str,
}

/// A fresh 8-hex nonce that names this input in the transcript.
pub fn fresh_nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

/// The header line keeps the first character off `/`, `!` and `#` and names the person.
pub use crate::services::tui_input::human_frame::plain_inject as frame;

pub(super) fn transcript_submission(
    path: &Path,
    offset: u64,
    nonce: &str,
    expected: &str,
) -> Option<bool> {
    let handle = same_file::Handle::from_path(path).ok()?;
    let mut file = handle.as_file();
    if file.metadata().ok()?.len() < offset || !history::registered(nonce, path, expected) {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    let mut position = offset;
    while reader
        .read_until(b'\n', &mut line)
        .is_ok_and(|read| read > 0)
    {
        let start = position;
        position += line.len() as u64;
        if line.ends_with(b"\n")
            && let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line)
            && let Some((text, has_nontext)) = human_input_text(&record)
            && text.contains(expected)
        {
            if !same_file::Handle::from_path(path).is_ok_and(|current| current == handle) {
                return None;
            }
            if !has_nontext && receipt::exact(&text, expected) {
                let kind = match record.get("type").and_then(|v| v.as_str()) {
                    Some("queue-operation") => "enqueue",
                    Some("attachment") => "command",
                    _ => "user",
                };
                let row = record.get("uuid").and_then(|v| v.as_str()).or_else(|| {
                    record
                        .pointer("/attachment/source_uuid")
                        .and_then(|v| v.as_str())
                });
                if let Some(confirmed) = history::receipt(nonce, path, start, kind, row, expected) {
                    return Some(confirmed);
                }
            } else if (receipt::exact(text.trim(), expected.trim()) || !history::known(&text))
                && receipt::take_mixed(path, nonce, &text)
            {
                return Some(false);
            }
        }
        line.clear();
    }
    None
}

/// Text and non-text presence in an enqueue, queued command or non-meta user prompt.
/// Extra non-text blocks prevent an exact frame receipt even when its text matches.
fn human_input_text(record: &serde_json::Value) -> Option<(String, bool)> {
    if record.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) {
        return None;
    }
    let text_of = |value: &serde_json::Value| -> Option<(String, bool)> {
        match value {
            serde_json::Value::String(text) => Some((text.clone(), false)),
            serde_json::Value::Array(blocks) => Some((
                blocks
                    .iter()
                    .filter(|block| block.get("type").and_then(|t| t.as_str()) == Some("text"))
                    .filter_map(|block| block.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n"),
                blocks
                    .iter()
                    .any(|block| block.get("type").and_then(|t| t.as_str()) != Some("text")),
            )),
            _ => None,
        }
    };
    match record.get("type")?.as_str()? {
        "queue-operation" if record.get("operation")?.as_str()? == "enqueue" => {
            text_of(record.get("content")?)
        }
        "attachment" => {
            let attachment = record.get("attachment")?;
            if attachment.get("type")?.as_str()? != "queued_command" {
                return None;
            }
            if attachment
                .get("commandMode")
                .and_then(|mode| mode.as_str())
                .is_some_and(|mode| mode != "prompt")
            {
                return None;
            }
            text_of(attachment.get("prompt")?)
        }
        "user" if record.get("isMeta").and_then(|v| v.as_bool()) != Some(true) => {
            text_of(record.get("message")?.get("content")?)
        }
        _ => None,
    }
}

pub use screen::modal;

/// The composer's whole text when it reads without loss, for matching a recorded frame.
pub(crate) fn typed_body(capture: &str) -> Option<String> {
    screen::typed_body(capture)
}

pub(crate) use screen::ModalScan;

pub use screen::Screen;

pub(crate) fn screen_refusal(session: &str, path: &Path, pane: Option<&str>) -> Option<Screen> {
    use crate::services::claude_tui::{
        dialog::{DialogKind, session_dialog_kind},
        startup_dialog::startup_dialog_at_bottom,
    };
    use crate::services::tmux_common::CLAUDE_TUI_READINESS_SCAN_LINES as SCAN_LINES;
    use crate::services::tui_input::ansi::strip_ansi_escape_sequences;
    let pane = pane?;
    if let Some(DialogKind::SessionPaused) = session_dialog_kind(session, path, pane) {
        return Some(Screen::Modal {
            branch: "session_dialog_kind",
            matched_line: "Session paused",
        });
    }
    if let Some(matched_line) =
        startup_dialog_at_bottom(&strip_ansi_escape_sequences(pane), SCAN_LINES)
    {
        return Some(Screen::Modal {
            branch: "startup_dialog_at_bottom",
            matched_line,
        });
    }
    let controls = ModalScan::Submit.measured_controls(pane);
    if controls.selector
        && let Some(matched_line) = controls.matched_line
    {
        return Some(Screen::Modal {
            branch: "measured_controls",
            matched_line,
        });
    }
    None
}

pub(crate) fn confirm_sent(
    request: &Request<'_>,
    offset: u64,
    frame: &str,
    timing: &Timing,
) -> Result<(), ReceiptError> {
    await_receipt(
        (request.transcript, offset, request.nonce, frame),
        Instant::now() + timing.confirm_window,
        timing.confirm_poll,
    )
}

/// Polls the transcript after `offset` until `deadline` for the submission carrying `nonce`:
/// only the exact `text`, bare or in one paste block, is a receipt; another body is contaminated.
pub fn await_receipt(
    (transcript, offset, nonce, text): (&Path, u64, &str, &str),
    deadline: Instant,
    poll: Duration,
) -> Result<(), ReceiptError> {
    use std::ops::ControlFlow;
    let exact = crate::services::tui_input::poll::poll_until_deadline(
        deadline,
        poll,
        || {
            if let Some(exact) = transcript_submission(transcript, offset, nonce, text)
                && Instant::now() < deadline
            {
                ControlFlow::Break(exact)
            } else {
                ControlFlow::Continue(())
            }
        },
        || None,
        ReceiptError::NotObserved,
    )?;
    if exact {
        Ok(())
    } else {
        Err(ReceiptError::ContaminatedSubmit)
    }
}
