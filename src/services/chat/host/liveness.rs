use super::SharedData;
use crate::domain::provider::ProviderKind;
use crate::services::provider::CancelToken;
use std::sync::Arc;

pub const fn terminal_evidence_allows_mailbox_release(
    mailbox_holds_active_turn: bool,
    release_authorized: bool,
    tui_structurally_idle: Option<bool>,
) -> bool {
    mailbox_holds_active_turn && release_authorized && matches!(tui_structurally_idle, Some(true))
}

pub fn tui_structurally_idle(_: &ProviderKind, token: &Arc<CancelToken>) -> Option<bool> {
    if token.hosted_interrupt_state().is_some() || token.tmux_session_name().is_some() {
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
#[path = "liveness/hosted_turn_end.rs"]
pub(in crate::services::chat) mod hosted_turn_end;

#[cfg(test)]
#[path = "liveness/krx_discord_dl_tests.rs"]
mod krx_discord_dl_tests;
