use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::Arc;

use super::{RelaySuppressionSender, RolloutParseState, finish_hosted_turn};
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
        let kind = finish_hosted_turn(&mut state)?;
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
    let (mut line, mut through) = (Vec::new(), 0);
    while state.accept_next_record(actor) {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).ok()?;
        if read == 0 {
            break;
        }
        through += read as u64;
        if line.last() != Some(&b'\n') {
            take_whole_tail(&mut line, None, &mut state, actor, || through == want);
            break;
        }
        super::process_rollout_line_bytes(&line, None, &mut state);
    }
    through += io::copy(&mut reader, &mut io::sink()).ok()?;
    (through == want).then_some(state)
}

pub(super) fn take_whole_tail(
    partial: &mut Vec<u8>,
    sender: Option<&RelaySuppressionSender<'_>>,
    state: &mut RolloutParseState,
    actor: &CancelToken,
    gone: impl FnOnce() -> bool,
) -> bool {
    if !whole(partial) || !state.accept_next_record(actor) || !gone() {
        return false;
    }
    let line = std::mem::take(partial);
    super::process_rollout_line_bytes(&line, sender, state);
    true
}

fn whole(partial: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(partial).is_ok()
}
