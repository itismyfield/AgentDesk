use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::mpsc;

use super::{HostedTurnLines, SourceFileIdentity, start_offset};
use crate::services::agent_protocol::{NativeTerminalKind, StreamMessage};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    pub kind: NativeTerminalKind,
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub result: String,
    pub output: Vec<TurnOutput>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutput {
    Text(String),
    Tool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unobserved;

pub fn replay_hosted_turn(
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnRead {
    Terminal(Terminal),
    NoTerminal,
    Mixed { after_prompt: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndedTurn {
    Terminal,
    NoTerminal,
    Mixed,
}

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

pub(super) fn read_ended(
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
    lines: HostedTurnLines,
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
            lines: HostedTurnLines::default(),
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

pub(crate) fn ended_tail(
    path: &str,
    (from, opened): (u64, SourceFileIdentity),
    submitted_at: chrono::DateTime<chrono::Utc>,
    gone: impl Fn() -> bool,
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
    let mut ends = || ended_turn(&mut file, submitted_at, len) == Ok(EndedTurn::Terminal);
    (whole && gone() && ends()).then_some(tail)
}
