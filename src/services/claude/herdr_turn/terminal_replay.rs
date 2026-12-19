//! A Herdr Claude turn read back from its transcript: its own terminal, or why none can be named.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::mpsc;

use super::{
    HerdrTurnLines, SourceFileIdentity, StreamLineState, is_turn_output, is_turn_prompt,
    start_offset,
};
use crate::services::agent_protocol::{NativeTerminalKind, StreamMessage};
use crate::services::claude_tui::source_verify::{
    FirstRecord, OpenedTranscript, observe_open_transcript,
};
use crate::services::tui_turn_state::{
    ClaudeClassifierTurn, TuiTurnState, claude_sidechain_record,
};
use serde_json::Value;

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
#[cfg(any(test, feature = "test-support"))]
pub fn replay_herdr_turn(
    file: &mut File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
) -> Option<(u64, NativeTerminalKind, u64)> {
    replay_terminal(file, submitted_at, len, None)
}

pub fn replay_bound_herdr_turn(
    file: &mut File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
    (session, floor): (&str, u64),
) -> Option<(u64, NativeTerminalKind, u64)> {
    replay_terminal(file, submitted_at, len, Some((session, floor)))
}

fn replay_terminal(
    file: &mut File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
    scope: Option<(&str, u64)>,
) -> Option<(u64, NativeTerminalKind, u64)> {
    let mut replay = Replay::new(submitted_at);
    read_records(
        file,
        len,
        true,
        scope.map(|(session, _)| session),
        |start, end, line, scope, complete| {
            replay.observe(start, end, line, scope, complete, false);
        },
    )
    .ok()?;
    let terminal = replay.terminal?;
    if replay.lines.classifier_task_seen && scope.is_none_or(|(_, floor)| terminal.start < floor) {
        return None;
    }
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
    let (mut last, mut closed) = (None::<HerdrTurnLines>, None);
    let (tx, rx) = mpsc::channel();
    let clean_tail = read_records(
        file,
        len,
        false,
        None,
        |start, end, line, scope, complete| {
            if let Some(replay) = &mut replay {
                replay.observe(start, end, line, scope, complete, true);
            }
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
        },
    )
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
    read_records(
        file,
        len,
        true,
        None,
        |start, end, line, scope, complete| {
            replay.observe(start, end, line, scope, complete, keep_output);
        },
    )?;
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

    fn observe(
        &mut self,
        offset: u64,
        end: u64,
        line: &str,
        scope: Option<ClassifierRecord<'_>>,
        complete: bool,
        keep_output: bool,
    ) {
        if self.terminal.is_some() {
            return;
        }
        if self.start.is_none() && start_offset::eligible(line, &self.submitted_at) {
            self.start = Some(offset);
            if let Some(scope) = scope {
                self.lines = HerdrTurnLines::in_classifier_source(scope.session, scope.idle_before);
            }
        }
        let Some(start) = self.start else { return };
        let (seen, mixed) = (self.lines.prompt_seen, self.lines.mixed);
        if complete {
            self.lines.process(line, &self.tx);
        } else {
            self.lines.process_unterminated(line, &self.tx);
        }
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

impl HerdrTurnLines {
    pub(crate) fn in_classifier_source(session: &str, idle_boundary: bool) -> Self {
        Self {
            stream: StreamLineState::for_claude_source(session, idle_boundary),
            ..Self::default()
        }
    }

    pub(super) fn process_unterminated(
        &mut self,
        line: &str,
        sender: &mpsc::Sender<StreamMessage>,
    ) -> bool {
        if self.classifier_task_seen
            && serde_json::from_str(line)
                .is_ok_and(|row| TuiTurnState::claude_classifier_target(&row, None).is_some())
        {
            return true;
        }
        self.process(line, sender)
    }
}

#[derive(Clone, Copy)]
struct ClassifierRecord<'a> {
    session: &'a str,
    idle_before: bool,
}

struct ClassifierTrail {
    session: String,
    turn: ClaudeClassifierTurn,
}

impl ClassifierTrail {
    fn new(session: &str, idle: bool) -> Option<Self> {
        uuid::Uuid::parse_str(session)
            .ok()
            .filter(|id| !id.is_nil())?;
        Some(Self {
            session: session.into(),
            turn: ClaudeClassifierTurn::new(idle),
        })
    }

    fn observe(&mut self, row: Option<&Value>) -> ClassifierRecord<'_> {
        let idle_before = self.turn.idle;
        if let Some(row) = row {
            self.turn.observe(row, Some(&self.session));
        } else {
            self.turn = ClaudeClassifierTurn::default();
        }
        ClassifierRecord {
            session: &self.session,
            idle_before,
        }
    }
}

pub(super) fn classifier_prefix_idle(file: &File, start: u64, session: &str) -> Option<bool> {
    let mut source = file;
    source.seek(SeekFrom::Start(0)).ok()?;
    let OpenedTranscript::Opened {
        first: FirstRecord::Session(actual),
        ..
    } = observe_open_transcript(file).ok()?
    else {
        return None;
    };
    if actual != session {
        return None;
    }
    let begin = start.saturating_sub(TuiTurnState::CLAUDE_CLASSIFIER_PREFIX_BYTES);
    let mut trail = ClassifierTrail::new(session, begin == 0)?;
    source.seek(SeekFrom::Start(begin)).ok()?;
    let mut prefix = Vec::new();
    source.take(start - begin).read_to_end(&mut prefix).ok()?;
    if prefix.len() as u64 != start - begin || (!prefix.is_empty() && !prefix.ends_with(b"\n")) {
        return None;
    }
    let rows = prefix
        .split(|byte| *byte == b'\n')
        .skip((begin != 0) as usize);
    for row in rows.filter(|row| !row.trim_ascii().is_empty()) {
        trail.observe(serde_json::from_slice::<Value>(row).ok().as_ref());
    }
    Some(trail.turn.idle)
}

/// Visits records within the sampled length and reports whether its tail is empty or whitespace.
fn read_records(
    file: &mut std::fs::File,
    len: u64,
    accept_final_json: bool,
    session: Option<&str>,
    mut visit: impl FnMut(u64, u64, &str, Option<ClassifierRecord<'_>>, bool),
) -> Result<bool, Unobserved> {
    file.seek(SeekFrom::Start(0)).map_err(|_| Unobserved)?;
    let identified = session
        .filter(|_| SourceFileIdentity::from_open_file(file) != SourceFileIdentity::Unavailable);
    let mut reader = BufReader::new(file.take(len));
    let mut trail = None;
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
            let text = std::str::from_utf8(&line);
            let text = match text {
                Ok(text) => text,
                Err(_) if trail.is_some() => "\u{fffd}",
                Err(_) => "",
            };
            if !text.trim().is_empty() {
                let row = (identified.is_some() && (start == 0 || trail.is_some()))
                    .then(|| serde_json::from_str::<Value>(text).ok())
                    .flatten();
                if start == 0
                    && let Some(session) = identified
                {
                    let native = row.as_ref().and_then(|row| row["sessionId"].as_str());
                    if native.is_some_and(|seen| seen != session) {
                        return Err(Unobserved);
                    }
                    trail = row
                        .as_ref()
                        .filter(|row| native == Some(session) && !claude_sidechain_record(row))
                        .and_then(|_| ClassifierTrail::new(session, true));
                }
                let scope = trail.as_mut().map(|trail| trail.observe(row.as_ref()));
                visit(start, end, text, scope, true);
            }
        } else {
            if end != len {
                return Err(Unobserved);
            }
            if accept_final_json
                && let Ok(text) = std::str::from_utf8(&line)
                && serde_json::from_str::<serde_json::Value>(text).is_ok()
            {
                visit(start, end, text, None, false);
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
