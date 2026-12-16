//! Bridge admission and the row pass re-read a Herdr Codex turn under the tail's acceptance.

use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::Arc;

use super::{
    NextRecord, RecordAcceptance, RelaySuppressionSender, RolloutParseState, herdr_terminal_kind,
    promote_own_task_complete_fallback_text,
};
use crate::services::agent_protocol::{
    CodexTurnError, NativeTerminalKind, StreamMessage, codex_payload_turn_id,
};
#[cfg(unix)]
use crate::services::claude::herdr_turn::EndedTurn;
use crate::services::provider::CancelToken;

/// A turn's first provider terminal as the live tail accepts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayedTerminal {
    pub(super) kind: NativeTerminalKind,
    pub(super) end: u64,
    pub(crate) result: String,
    pub(super) error: Option<CodexTurnError>,
}

impl ReplayedTerminal {
    pub fn into_parts(self) -> (NativeTerminalKind, u64, Option<CodexTurnError>) {
        (self.kind, self.end, self.error)
    }
}

impl super::RolloutRecordDecoder {
    /// Replays the pinned input and confirms its named completion is still the latest turn.
    /// Returns the terminal offset and whether the turn produced any deliverable output.
    pub fn closed_own_herdr_turn(
        file: &mut std::fs::File,
        start: u64,
        len: u64,
    ) -> Option<(u64, bool)> {
        let want = len.checked_sub(start)?;
        if start > 0 {
            file.seek(SeekFrom::Start(start - 1)).ok()?;
            let mut previous = [0];
            file.read_exact(&mut previous).ok()?;
            if previous != [b'\n'] {
                return None;
            }
        } else {
            file.seek(SeekFrom::Start(0)).ok()?;
        }
        let mut reader = BufReader::new(file.take(want));
        let mut state = RolloutParseState::default();
        let (mut line, mut through, mut end, mut output) = (Vec::new(), 0, None, false);
        while through < want {
            line.clear();
            through += reader.read_until(b'\n', &mut line).ok()? as u64;
            if line.last() != Some(&b'\n') {
                return None;
            }
            let record: serde_json::Value = serde_json::from_slice(&line).ok()?;
            if end.is_some() {
                let payload = &record["payload"];
                if record["type"] != "event_msg"
                    || payload["type"] != "token_count"
                    || codex_payload_turn_id(payload)
                        .is_some_and(|turn| state.latest_turn.as_deref() != Some(turn))
                {
                    return None;
                }
                continue;
            }
            output |= super::rollout_messages(&record, &mut state)
                .iter()
                .any(|message| {
                    matches!(
                        message,
                        StreamMessage::Text { .. } | StreamMessage::ToolUse { .. }
                    )
                });
            match herdr_terminal_kind(&state) {
                Some(NativeTerminalKind::Completed) => end = Some(start + through),
                Some(NativeTerminalKind::Aborted) => return None,
                None => {}
            }
        }
        promote_own_task_complete_fallback_text(&mut state);
        if state.terminal_error.is_some() {
            return None;
        }
        Some((
            end?,
            output
                || !state.final_text.trim().is_empty()
                || state.agent_message_item_completed_seen
                || state.dropped_assistant_content,
        ))
    }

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
        if kind == NativeTerminalKind::Completed && state.terminal_error.is_none() {
            promote_own_task_complete_fallback_text(&mut state);
        }
        Some(ReplayedTerminal {
            kind,
            end: start.saturating_add(state.bytes_read),
            result: state.final_text,
            error: state.terminal_error,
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
