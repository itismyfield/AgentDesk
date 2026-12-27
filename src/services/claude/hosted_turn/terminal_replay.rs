use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::mpsc;

use super::{HostedTurnLines, SourceFileIdentity, start_offset};
use crate::services::agent_protocol::NativeTerminalKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unobserved;

pub fn replay_hosted_turn(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
) -> Option<(u64, NativeTerminalKind, u64)> {
    match read_ended(file, submitted_at, len).ok()? {
        TurnRead::Terminal(start, kind, end) => Some((start, kind, end)),
        TurnRead::NoTerminal | TurnRead::Mixed => None,
    }
}

enum TurnRead {
    Terminal(u64, NativeTerminalKind, u64),
    NoTerminal,
    Mixed,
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
    Ok(match read_ended(file, submitted_at, len)? {
        TurnRead::Terminal(..) => EndedTurn::Terminal,
        TurnRead::NoTerminal => EndedTurn::NoTerminal,
        TurnRead::Mixed => EndedTurn::Mixed,
    })
}

fn read_ended(
    file: &mut std::fs::File,
    submitted_at: chrono::DateTime<chrono::Utc>,
    len: u64,
) -> Result<TurnRead, Unobserved> {
    let mut lines = HostedTurnLines::default();
    let (tx, rx) = mpsc::channel();
    let mut start = None;
    let mut terminal = None;
    read_records(file, len, |offset, end, line| {
        if terminal.is_some() {
            return;
        }
        if start.is_none() && start_offset::eligible(line, &submitted_at) {
            start = Some(offset);
        }
        let Some(start) = start else { return };
        lines.process(line, &tx);
        rx.try_iter().for_each(drop);
        if let Some(kind) = lines.terminal() {
            terminal = Some(TurnRead::Terminal(start, kind, end));
        }
    })?;
    Ok(terminal.unwrap_or(if lines.mixed {
        TurnRead::Mixed
    } else {
        TurnRead::NoTerminal
    }))
}

fn read_records(
    file: &mut std::fs::File,
    len: u64,
    mut visit: impl FnMut(u64, u64, &str),
) -> Result<(), Unobserved> {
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
            if let Ok(text) = std::str::from_utf8(&line)
                && serde_json::from_str::<serde_json::Value>(text).is_ok()
            {
                visit(start, end, text);
            }
            return Ok(());
        }
        start = end;
    }
    Ok(())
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
