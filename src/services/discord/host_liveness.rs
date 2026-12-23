use super::SharedData;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::session_host::{
    HostLiveness, operation_policy::historical_execution_liveness,
};
use std::sync::Arc;
/// A known historical host must confirm death; missing evidence never stands for absence.
pub fn historical_execution_ended(name: &str) -> bool {
    historical_execution_liveness(name) == Some(HostLiveness::DeadOrAbsent)
}

/// Shared #5176 terminal-evidence conjunction.
///
/// Cancel surfaces pass `release_authorized = token.cancelled`.  The #5068
/// finalizer reconciler passes an exact episode-nonce match between the
/// terminal submission and the residual mailbox token.  Both callers must
/// independently prove that no inflight bridge owns the turn and that the TUI
/// is structurally terminal. Keeping the conjunction here prevents the two
/// recovery surfaces from drifting toward different definitions of a zombie.
pub const fn terminal_evidence_allows_mailbox_release(
    mailbox_holds_active_turn: bool,
    release_authorized: bool,
    bridge_live: bool,
    tui_structurally_idle: Option<bool>,
) -> bool {
    mailbox_holds_active_turn
        && release_authorized
        && !bridge_live
        && matches!(tui_structurally_idle, Some(true))
}

pub fn tui_structurally_idle(_: &ProviderKind, token: &Arc<CancelToken>) -> Option<bool> {
    if token.herdr_interrupt_state().is_some() || token.tmux_session_name().is_some() {
        return None;
    }
    let captured = token.captured_child_process()?;
    match captured.identity?.probe(captured.pid) {
        crate::services::process::ProcessIdentityProbe::Same => Some(false),
        crate::services::process::ProcessIdentityProbe::GoneOrReused => Some(true),
        crate::services::process::ProcessIdentityProbe::ProbeError => None,
    }
}

#[cfg(unix)]
pub(in crate::services::discord) mod herdr_turn_end;

#[cfg(test)]
mod krx_discord_dl_tests;
#[cfg(all(test, unix))]
mod krx_discord_dl_unix_tests;
