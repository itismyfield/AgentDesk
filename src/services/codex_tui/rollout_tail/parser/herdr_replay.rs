//! Bridge admission and the row pass re-read a Herdr Codex turn under the tail's acceptance.

use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::Arc;

use super::{
    NextRecord, RecordAcceptance, RelaySuppressionSender, RolloutParseState, herdr_terminal_kind,
    promote_own_task_complete_fallback_text,
};
use crate::services::agent_protocol::NativeTerminalKind;
#[cfg(unix)]
use crate::services::claude::herdr_turn::EndedTurn;
use crate::services::provider::CancelToken;

/// A turn's first provider terminal as the live tail accepts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayedTerminal {
    pub kind: NativeTerminalKind,
    pub end: u64,
    pub(crate) result: String,
}

impl super::RolloutRecordDecoder {
    /// Replays `file` from the turn's own `start` up to `len` under the tail's acceptance policy;
    /// `None` when no record before `len` ends the turn.
    pub fn replay_herdr_turn(
        file: &mut std::fs::File,
        start: u64,
        len: u64,
        actor: &Arc<CancelToken>,
    ) -> Option<ReplayedTerminal> {
        let mut state = replay(file, (start, len), Some(actor), false)?;
        let kind = herdr_terminal_kind(&state)?;
        if kind == NativeTerminalKind::Completed {
            promote_own_task_complete_fallback_text(&mut state);
        }
        Some(ReplayedTerminal {
            kind,
            end: start.saturating_add(state.bytes_read),
            result: state.final_text,
        })
    }

    /// The same replay read for what ended the turn. `None` when the file cannot be read.
    #[cfg(unix)]
    pub fn replay_ended_herdr_turn(
        file: &mut std::fs::File,
        start: u64,
        len: u64,
        actor: &Arc<CancelToken>,
    ) -> Option<EndedTurn> {
        Some(ended(&replay(file, (start, len), Some(actor), false)?))
    }

    /// A row's read after its token is gone: it stops at the turn's first terminal, so a later
    /// turn's records never decide it. `None` when the file cannot be read.
    #[cfg(unix)]
    pub fn replay_restored_herdr_turn(
        file: &mut std::fs::File,
        start: u64,
        len: u64,
    ) -> Option<EndedTurn> {
        Some(ended(&replay(file, (start, len), None, true)?))
    }
}

#[cfg(unix)]
fn ended(state: &RolloutParseState) -> EndedTurn {
    match herdr_terminal_kind(state) {
        Some(_) => EndedTurn::Terminal,
        None if state.mixed_turn => EndedTurn::Mixed,
        None => EndedTurn::NoTerminal,
    }
}

fn replay(
    file: &mut std::fs::File,
    (start, len): (u64, u64),
    actor: Option<&Arc<CancelToken>>,
    stop_at_terminal: bool,
) -> Option<RolloutParseState> {
    let want = len.checked_sub(start)?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut reader = BufReader::new(file.take(want));
    let (tx, rx) = std::sync::mpsc::channel();
    let sender = super::super::RelaySuppressionSender::new(&tx, None);
    let accept = RecordAcceptance::new(actor);
    let stopped =
        |state: &RolloutParseState| stop_at_terminal && herdr_terminal_kind(state).is_some();
    let mut state = RolloutParseState::default();
    let (mut line, mut through) = (Vec::new(), 0);
    while accept.accept_next_record(&state) != NextRecord::StopBefore && !stopped(&state) {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).ok()?;
        if read == 0 {
            break;
        }
        through += read as u64;
        if line.last() != Some(&b'\n') {
            take_whole_tail(&mut line, (&sender, &mut state), &accept, || {
                through == want
            });
            break;
        }
        state.record(read);
        super::process_rollout_line_bytes(&line, &sender, &mut state);
        rx.try_iter().for_each(drop);
    }
    // A file cut after its length was sampled reads short, including after a terminal.
    through += io::copy(&mut reader, &mut io::sink()).ok()?;
    (through == want).then_some(state)
}

/// A final record without its newline, once `gone` says its writer is gone, counts as the tail's
/// last record when it parses whole; it ends where the file does.
pub(super) fn take_whole_tail(
    partial: &mut Vec<u8>,
    (sender, state): (&RelaySuppressionSender<'_>, &mut RolloutParseState),
    accept: &RecordAcceptance<'_>,
    gone: impl FnOnce() -> bool,
) -> bool {
    if !whole(partial) || accept.accept_next_record(state) == NextRecord::StopBefore || !gone() {
        return false;
    }
    let line = std::mem::take(partial);
    state.record(line.len());
    super::process_rollout_line_bytes(&line, sender, state);
    true
}

fn whole(partial: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(partial).is_ok()
}
