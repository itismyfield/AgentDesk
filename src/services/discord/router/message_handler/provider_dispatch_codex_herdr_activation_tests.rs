use super::super::*;
use crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE;
use crate::services::provider::herdr_before_start::{ExitDecision, seal_exit};

fn configured_switch_on() -> crate::config_live_reload::TestLiveGuard {
    let restore = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let mut live = crate::config_live_reload::current()
        .map(|config| (*config).clone())
        .unwrap_or_default();
    live.runtime.herdr_cancel_enabled = Some(true);
    crate::config_live_reload::install(live);
    restore
}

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
