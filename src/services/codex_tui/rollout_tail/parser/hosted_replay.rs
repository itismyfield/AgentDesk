use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::Arc;

use super::{
    NextRecord, RecordAcceptance, RelaySuppressionSender, RolloutParseState, hosted_terminal_kind,
    promote_own_task_complete_fallback_text,
};
use crate::services::agent_protocol::{CodexTurnError, NativeTerminalKind};
use crate::services::provider::CancelToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayedTerminal {
    pub(super) kind: NativeTerminalKind,
    pub(super) end: u64,
    pub(crate) result: String,
    pub(super) error: Option<CodexTurnError>,
}

impl super::RolloutRecordDecoder {
    pub fn replay_hosted_turn(
        file: &mut std::fs::File,
        start: u64,
        len: u64,
        actor: &Arc<CancelToken>,
    ) -> Option<ReplayedTerminal> {
        let mut state = replay(file, (start, len), actor)?;
        let kind = hosted_terminal_kind(&state)?;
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
}

fn replay(
    file: &mut std::fs::File,
    (start, len): (u64, u64),
    actor: &Arc<CancelToken>,
) -> Option<RolloutParseState> {
    let want = len.checked_sub(start)?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut state = RolloutParseState {
        prior_turn: actor.codex_prior_at(file, start),
        ..Default::default()
    };
    let mut reader = BufReader::new(file.take(want));
    let (tx, rx) = std::sync::mpsc::channel();
    let sender = super::super::RelaySuppressionSender::new(&tx, None);
    let accept = RecordAcceptance::new(actor);
    let (mut line, mut through) = (Vec::new(), 0);
    while accept.accept_next_record(&state) != NextRecord::StopBefore {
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
    through += io::copy(&mut reader, &mut io::sink()).ok()?;
    (through == want).then_some(state)
}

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
