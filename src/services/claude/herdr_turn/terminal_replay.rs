//! A Herdr Claude turn read back from its transcript: its own terminal, or why none can be named.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::mpsc;

use super::{
    ClaudeRecord, HerdrTurnLines, SourceFileIdentity, StreamLineState,
    process_claude_transcript_line, start_offset,
};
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

/// Admission's re-read of a Claude turn from its descriptor: from the first record stamped at or
/// after the input, as the reader starts, to the first terminal `HerdrTurnLines` accepts.
pub fn replay_herdr_turn(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
) -> Option<(u64, NativeTerminalKind, u64)> {
    let mut replay = Replay::new(submitted_at);
    read_records(file, len, true, |start, end, line| {
        replay.observe(start, end, line, false);
    })
    .ok()?;
    let terminal = replay.terminal?;
    Some((terminal.start, terminal.kind, terminal.end))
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
    let mut replay = submitted_at.map(Replay::new);
    let (mut last, mut closed) = (None::<StreamLineState>, None);
    let (tx, rx) = mpsc::channel();
    let clean_tail = read_records(file, len, false, |start, end, line| {
        if let Some(replay) = &mut replay {
            replay.observe(start, end, line, true);
        }
        let Ok(json) = serde_json::from_str(line) else {
            return;
        };
        let row = ClaudeRecord::new(&json);
        if row.sidechain {
            return;
        }
        if row.root_prompt() {
            last = Some(StreamLineState::new());
            closed = None;
        }
        if let Some(turn) = &mut last {
            process_claude_transcript_line(line, &tx, turn);
            rx.try_iter().for_each(drop);
            if turn.turn_ended {
                closed = Some(end);
                last = None;
            }
        } else if closed.is_some() && row.root_output() {
            closed = None;
        }
    })
    .ok()?;
    clean_tail
        .then_some(closed)
        .flatten()
        .map(|end| (replay.map(Replay::finish), end))
}

/// The row end's E read once the writer is gone, as `ended_turn` reads the transcript.
pub fn ended_turn_read(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
) -> Result<TurnRead, Unobserved> {
    read_ended(file, submitted_at, len, true)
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
    Ok(match read_ended(file, submitted_at, len, false)? {
        TurnRead::Terminal(_) => EndedTurn::Terminal,
        TurnRead::NoTerminal => EndedTurn::NoTerminal,
        TurnRead::Mixed { .. } => EndedTurn::Mixed,
    })
}

fn read_ended(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
    keep_output: bool,
) -> Result<TurnRead, Unobserved> {
    let mut replay = Replay::new(submitted_at);
    read_records(file, len, true, |start, end, line| {
        replay.observe(start, end, line, keep_output);
    })?;
    Ok(replay.finish())
}

struct Replay {
    submitted_at: chrono::DateTime<chrono::Utc>,
    start: Option<u64>,
    terminal: Option<Terminal>,
    lines: HerdrTurnLines,
    after_prompt: bool,
    output: Vec<TurnOutput>,
    tx: mpsc::Sender<StreamMessage>,
    rx: mpsc::Receiver<StreamMessage>,
}

impl Replay {
    fn new(submitted_at: chrono::DateTime<chrono::Utc>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            submitted_at,
            start: None,
            terminal: None,
            lines: HerdrTurnLines::default(),
            after_prompt: false,
            output: Vec::new(),
            tx,
            rx,
        }
    }

    fn observe(&mut self, offset: u64, end: u64, line: &str, keep_output: bool) {
        if self.terminal.is_some() {
            return;
        }
        if self.start.is_none() && start_offset::eligible(line, &self.submitted_at) {
            self.start = Some(offset);
        }
        let Some(start) = self.start else { return };
        let seen = self.lines.stream.submitted_prompt.is_some();
        let mixed = self.lines.mixed;
        self.lines.process(line, &self.tx);
        self.after_prompt |= !mixed && self.lines.mixed && seen;
        for message in self.rx.try_iter() {
            if keep_output {
                match message {
                    StreamMessage::Text { content } => self.output.push(TurnOutput::Text(content)),
                    StreamMessage::ToolUse { .. } => self.output.push(TurnOutput::Tool),
                    _ => {}
                }
            }
        }
        if let Some(kind) = self.lines.terminal() {
            self.terminal = Some(Terminal {
                kind,
                start,
                end,
                result: if keep_output {
                    self.lines.result().0
                } else {
                    String::new()
                },
                output: std::mem::take(&mut self.output),
            });
        }
    }

    fn finish(self) -> TurnRead {
        match self.terminal {
            Some(terminal) => TurnRead::Terminal(terminal),
            None if self.lines.mixed => TurnRead::Mixed {
                after_prompt: self.after_prompt,
            },
            None => TurnRead::NoTerminal,
        }
    }
}

/// Visits records within the sampled length and reports whether its tail is empty or whitespace.
fn read_records(
    file: &mut std::fs::File,
    len: u64,
    accept_final_json: bool,
    mut visit: impl FnMut(u64, u64, &str),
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
            if let Ok(text) = std::str::from_utf8(&line)
                && !text.trim().is_empty()
            {
                visit(start, end, text);
            }
        } else {
            if end != len {
                return Err(Unobserved);
            }
            if accept_final_json
                && let Ok(text) = std::str::from_utf8(&line)
                && serde_json::from_str::<serde_json::Value>(text).is_ok()
            {
                visit(start, end, text);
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
