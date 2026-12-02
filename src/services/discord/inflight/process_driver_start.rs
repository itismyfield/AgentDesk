//! Marks a start whose turn runs on a process driver (stream-json/process CLI) rather than a TUI.
//! Headless intake and Discord intake both call this so the resumed-session banner rule matches.
use super::InflightTurnState;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::turn_host::TurnHost;

/// Who started the turn. Headless intake already ran managed providers without a runtime on the
/// process driver; Discord intake leaves those starts out of the suppression scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartEntry {
    Headless,
    DiscordIntake,
}

/// Sets `headless_process_start` when the start runs on a process driver: an explicit process
/// backend, or a provider without a managed tmux backend (agy, grok, opencode). TUI/Herdr stay false.
pub fn stamp_process_driver_start(
    state: &mut InflightTurnState,
    host: &TurnHost,
    entry: StartEntry,
) {
    let process_cli = state
        .provider_kind()
        .is_some_and(|provider| !provider.uses_managed_tmux_backend());
    state.headless_process_start = matches!(host, TurnHost::Tmux)
        && match state.runtime_kind {
            Some(RuntimeHandoffKind::ProcessBackend) => true,
            Some(_) => false,
            None => process_cli || entry == StartEntry::Headless,
        };
}
