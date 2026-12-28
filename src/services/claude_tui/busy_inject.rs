mod receipt;
mod screen;

pub(crate) use receipt::question_answer;
pub use receipt::{exact as exact_receipt, pasted_inner};
#[cfg(test)]
mod receipt_interleave_tests;
pub use screen::Screen;

use crate::services::tui_input::human_frame::history;
use std::io::{BufRead, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

pub use crate::services::tui_input::busy_inject::MAX_INPUT_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Veto {
    InvalidInput,
    LockContended,
    PaneUnavailable,
    NotBusy,
    TranscriptUnavailable,
    LoadFailed,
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
    pub name: &'a str,
    pub nonce: &'a str,
    pub text: &'a str,
}

pub fn fresh_nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

pub use crate::services::tui_input::human_frame::plain_inject as frame;

pub(super) fn transcript_submission(
    path: &Path,
    offset: u64,
    nonce: &str,
    expected: &str,
) -> Option<bool> {
    let handle = same_file::Handle::from_path(path).ok()?;
    let mut file = handle.as_file();
    let source = history::v2::prepared_source(nonce, path, expected)?;
    if offset < source.offset || file.metadata().ok()?.len() < offset {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let expected = history::transcript_frame(&source.provider, expected);
    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 || !line.ends_with(b"\n") {
            return None;
        }
        if let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line)
            && record
                .get("sessionId")
                .is_none_or(|s| s == source.session_id.as_str())
            && let Some((text, has_nontext)) = human_input_text(&record)
        {
            let body = history::transcript_frame(&source.provider, &text);
            if !body.contains(expected.as_ref()) {
                continue;
            }
            if !same_file::Handle::from_path(path).is_ok_and(|current| current == handle) {
                return None;
            }
            if !has_nontext && receipt::exact(&body, &expected) {
                return Some(true);
            }
            if receipt::take_mixed(path, nonce, &text) {
                return Some(false);
            }
        }
    }
}

fn human_input_text(record: &serde_json::Value) -> Option<(String, bool)> {
    if record["isSidechain"] == true {
        return None;
    }
    let text_of = |value: &serde_json::Value| -> Option<(String, bool)> {
        match value {
            serde_json::Value::String(text) => Some((text.clone(), false)),
            serde_json::Value::Array(blocks) => Some((
                blocks
                    .iter()
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                blocks.iter().any(|block| block["type"] != "text"),
            )),
            _ => None,
        }
    };
    match record["type"].as_str()? {
        "queue-operation" if record["operation"] == "enqueue" => text_of(&record["content"]),
        "attachment" => {
            let attachment = &record["attachment"];
            if attachment["type"] != "queued_command"
                || attachment["commandMode"]
                    .as_str()
                    .is_some_and(|mode| mode != "prompt")
            {
                return None;
            }
            text_of(&attachment["prompt"])
        }
        "user" if record["isMeta"] != true => match question_answer(record) {
            Some(answer) => Some((answer.to_string(), false)),
            None => text_of(&record["message"]["content"]),
        },
        _ => None,
    }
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
