use super::super::*;
use crate::services::provider::cancel_token_claude_interrupt::{
    HERDR_CANCEL_OVERRIDE, herdr_cancel_enabled,
};
use crate::services::provider::herdr_before_start::{ExitDecision, seal_exit};

/// The live config with the Escape switch on, restored when dropped.
struct ConfiguredSwitch(crate::config::Config);

impl ConfiguredSwitch {
    fn on() -> Self {
        let previous = crate::config_live_reload::current()
            .map(|config| (*config).clone())
            .unwrap_or_default();
        let mut live = previous.clone();
        live.runtime.herdr_cancel_enabled = Some(true);
        crate::config_live_reload::install(live);
        Self(previous)
    }
}

impl Drop for ConfiguredSwitch {
    fn drop(&mut self) {
        crate::config_live_reload::install(self.0.clone());
    }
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
