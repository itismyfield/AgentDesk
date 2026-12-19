//! A Herdr Claude turn read back from its transcript: its own terminal, or why none can be named.

use crate::services::agent_protocol::claude_record::ClaudeClassifierTurn;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::mpsc;

use super::{HerdrTurnLines, SourceFileIdentity, is_turn_output, is_turn_prompt, start_offset};
use crate::services::agent_protocol::{NativeTerminalKind, StreamMessage};

/// A turn's provider terminal as `HerdrTurnLines` accepts it, and the record range it read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    pub kind: NativeTerminalKind,
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub result: String,
    /// The turn's streamed output in order, as the live bridge receives it.
    pub output: Vec<TurnOutput>,
}

/// A streamed assistant text chunk, or a tool use between chunks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutput {
    Text(String),
    Tool,
}

/// The transcript could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unobserved;

#[cfg(any(test, feature = "test-support"))]
pub fn replay_herdr_turn(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
) -> Option<(u64, NativeTerminalKind, u64)> {
    replay_bound_herdr_turn(file, submitted_at, len, ("", 0))
}

pub fn replay_bound_herdr_turn(
    file: &mut File,
    at: chrono::DateTime<chrono::Utc>,
    len: u64,
    (session, floor): (&str, u64),
) -> Option<(u64, NativeTerminalKind, u64)> {
    let TurnRead::Terminal(t) = read_turn(
        file,
        len,
        Some(at),
        Some((session, floor)),
        false,
        |_, _| {},
    )
    .ok()?
    .0
    else {
        return None;
    };
    Some((t.start, t.kind, t.end))
}

fn prefix_record(turn: &mut ClaudeClassifierTurn, session: &str, start: u64, line: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        *turn = Default::default();
        return start != 0;
    };
    turn.observe(&v, Some(session));
    start != 0 || (v["sessionId"] == session && v["isSidechain"] != true)
}

fn valid_session(session: &str) -> bool {
    uuid::Uuid::parse_str(session).is_ok_and(|u| !u.is_nil())
}

pub(super) fn classifier_prefix_idle(file: &File, start: u64, session: &str) -> Option<bool> {
    let mut turn = ClaudeClassifierTurn::new(true);
    let mut valid = valid_session(session);
    let whole = read_records(file, start, false, |offset, _, line, _| {
        valid &= prefix_record(&mut turn, session, offset, line);
    })
    .ok()?;
    (whole && valid).then_some(turn.idle)
}

/// What a transcript shows of the input's own turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnRead {
    Terminal(Terminal),
    /// No record is stamped at or after the input, or no terminal follows it yet.
    NoTerminal,
    /// Another turn's records share the range; `after_prompt` when they follow the input's prompt.
    Mixed {
        after_prompt: bool,
    },
}

/// The row end's I read: `None` unless the last turn closed, else the input's turn once its time
/// is known.
pub fn closed_turn_read(
    file: &mut std::fs::File,
    submitted_at: Option<chrono::DateTime<chrono::Utc>>,
    len: u64,
) -> Option<Option<TurnRead>> {
    closed_read(file, submitted_at, len).map(|(turn, _)| turn)
}

/// The terminal at the saved input belongs to the last turn in this complete read.
pub fn closed_own_turn(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    offset: u64,
    len: u64,
) -> Option<(Terminal, u64)> {
    let (Some(TurnRead::Terminal(terminal)), closing) = closed_read(file, Some(submitted_at), len)?
    else {
        return None;
    };
    (terminal.start >= offset && terminal.end == closing).then_some((terminal, closing))
}

fn closed_read(
    file: &mut std::fs::File,
    submitted_at: Option<chrono::DateTime<chrono::Utc>>,
    len: u64,
) -> Option<(Option<TurnRead>, u64)> {
    let (mut last, mut closed) = (None::<HerdrTurnLines>, None);
    let (tx, rx) = mpsc::channel();
    let (turn, clean_tail) = read_turn(file, len, submitted_at, None, true, |end, line| {
        if is_turn_prompt(line) {
            last = Some(HerdrTurnLines::default());
            closed = None;
        }
        if let Some(turn) = &mut last {
            turn.process(line, &tx);
            rx.try_iter().for_each(drop);
            if turn.terminal().is_some() {
                closed = Some(end);
                last = None;
            }
        } else if closed.is_some() && is_turn_output(line) {
            closed = None;
        }
    })
    .ok()?;
    clean_tail.then_some((submitted_at.map(|_| turn), closed?))
}

/// The row end's E read once the writer is gone, as `ended_turn` reads the transcript.
pub fn ended_turn_read(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
) -> Result<TurnRead, Unobserved> {
    Ok(read_turn(file, len, Some(submitted_at), None, true, |_, _| {})?.0)
}

/// What the row pass reads of a Herdr turn from its own start once its provider is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndedTurn {
    Terminal,
    NoTerminal,
    /// Another turn's records share the turn's range.
    Mixed,
}

/// The row pass's read once the writer is gone: a torn tail that parses whole is the last record,
/// any other is none, so only an unreadable transcript leaves the turn unobserved.
pub fn ended_turn(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
) -> Result<EndedTurn, Unobserved> {
    Ok(
        match read_turn(file, len, Some(submitted_at), None, false, |_, _| {})?.0 {
            TurnRead::Terminal(_) => EndedTurn::Terminal,
            TurnRead::NoTerminal => EndedTurn::NoTerminal,
            TurnRead::Mixed { .. } => EndedTurn::Mixed,
        },
    )
}

fn read_turn(
    file: &File,
    len: u64,
    at: Option<chrono::DateTime<chrono::Utc>>,
    mut bound: Option<(&str, u64)>,
    keep_output: bool,
    mut complete_row: impl FnMut(u64, &str),
) -> Result<(TurnRead, bool), Unobserved> {
    let (tx, rx) = mpsc::channel();
    let mut lines = HerdrTurnLines::default();
    let mut prefix = ClaudeClassifierTurn::new(true);
    let (mut start, mut terminal, mut after_prompt) = (None, None, false);
    let mut output = Vec::new();
    let clean = read_records(file, len, true, |offset, end, line, complete| {
        if complete {
            complete_row(end, line);
        }
        if terminal.is_some() {
            return;
        }
        if start.is_none() {
            if !at.is_some_and(|t| start_offset::eligible(line, &t)) {
                if let Some((session, _)) = bound
                    && !prefix_record(&mut prefix, session, offset, line)
                {
                    bound = None;
                }
                return;
            }
            start = Some(offset);
            if let Some((session, floor)) = bound
                && complete
                && offset >= floor
                && valid_session(session)
            {
                let idle = prefix.idle;
                if offset != 0 || prefix_record(&mut prefix, session, offset, line) {
                    lines = HerdrTurnLines::in_classifier_source(session, idle);
                }
            }
        }
        if !complete && lines.classifier_task_seen {
            return;
        }
        let Some(start) = start else { return };
        let (seen, mixed) = (lines.prompt_seen, lines.mixed);
        lines.process(line, &tx);
        after_prompt |= !mixed && lines.mixed && seen;
        for message in rx.try_iter() {
            match message {
                StreamMessage::Text { content } if keep_output => {
                    output.push(TurnOutput::Text(content))
                }
                StreamMessage::ToolUse { .. } if keep_output => output.push(TurnOutput::Tool),
                _ => {}
            }
        }
        terminal = lines.terminal().map(|kind| Terminal {
            kind,
            start,
            end,
            result: if keep_output {
                lines.result().0
            } else {
                String::new()
            },
            output: std::mem::take(&mut output),
        });
    })?;
    let turn = match terminal {
        Some(t) => TurnRead::Terminal(t),
        None if lines.mixed => TurnRead::Mixed { after_prompt },
        None => TurnRead::NoTerminal,
    };
    Ok((turn, clean))
}

/// Visits records within the sampled length and reports whether its tail is empty or whitespace.
fn read_records(
    mut file: &File,
    len: u64,
    accept_final_json: bool,
    mut visit: impl FnMut(u64, u64, &str, bool),
) -> Result<bool, Unobserved> {
    file.seek(SeekFrom::Start(0)).map_err(|_| Unobserved)?;
    let mut reader = BufReader::new(file.take(len));
    let mut line = Vec::new();
    let mut start = 0;
    while start < len {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|_| Unobserved)?;
        if read == 0 {
            return Err(Unobserved);
        }
        let end = start + read as u64;
        if line.last() == Some(&b'\n') {
            line.pop();
            let text = std::str::from_utf8(&line).unwrap_or("\u{fffd}");
            if !text.trim().is_empty() {
                visit(start, end, text, true);
            }
        } else {
            if end != len {
                return Err(Unobserved);
            }
            if accept_final_json
                && let Ok(text) = std::str::from_utf8(&line)
                && serde_json::from_str::<serde_json::Value>(text).is_ok()
            {
                visit(start, end, text, false);
            }
            return Ok(line.trim_ascii().is_empty());
        }
        start = end;
    }
    Ok(true)
}

/// The final record from `from` once the provider is gone, when it lacks only its newline, parses
/// whole, and `ended_turn` reads the turn's terminal there.
pub(crate) fn ended_tail(
    path: &str,
    (from, opened): (u64, SourceFileIdentity),
    submitted_at: chrono::DateTime<chrono::Utc>,
    target: &super::HerdrTarget,
) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if SourceFileIdentity::from_open_file(&file) != opened {
        return None;
    }
    let (mut tail, want) = (String::new(), len.checked_sub(from)?);
    file.seek(SeekFrom::Start(from)).ok()?;
    (&mut file).take(want).read_to_string(&mut tail).ok()?;
    let whole = tail.len() as u64 == want
        && !tail.contains('\n')
        && serde_json::from_str::<serde_json::Value>(&tail).is_ok();
    let gone = || target.provider_absent() == Ok(true) && !target.execution_alive();
    let mut ends = || ended_turn(&mut file, submitted_at, len) == Ok(EndedTurn::Terminal);
    (whole && gone() && ends()).then_some(tail)
}
