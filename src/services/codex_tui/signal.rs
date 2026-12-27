use std::path::Path;

use super::busy_inject::Veto;
use super::readiness::permission_asked;
use crate::services::claude_tui::host_input::HostedPane;
use crate::services::session_host::HostError;

pub trait CodexPane: HostedPane {
    fn asks_approval(&self) -> Result<bool, HostError>;
    fn admit(&self, _rollout: &Path) -> Result<(), Veto> {
        self.alive().then_some(()).ok_or(Veto::PaneUnavailable)
    }
}

pub fn awaits_answer(pane: &dyn CodexPane, nonce: &str, rollout: &Path) -> Result<bool, HostError> {
    Ok(pane.asks_approval()? || permission_asked(rollout, nonce))
}
