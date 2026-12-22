use super::super::*;
use crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE;
use crate::services::provider::herdr_before_start::{ExitDecision, seal_exit};

/// What a live turn showed before its terminal.
#[derive(Debug, PartialEq)]
struct Live {
    stop: Option<String>,
    intent: bool,
    escapes: usize,
    exit: ExitDecision,
    owns_mailbox: bool,
}

fn own_aborts(frames: &[StreamMessage]) -> usize {
    let aborted = |frame: &&StreamMessage| {
        matches!(frame, StreamMessage::CodexTuiTerminalDone { kind, .. }
            if *kind == crate::services::agent_protocol::NativeTerminalKind::Aborted)
    };
    frames.iter().filter(aborted).count()
}

#[path = "provider_dispatch_codex_herdr_http_cancel_tests.rs"]
mod http_cancel;
