use std::path::Path;

use super::busy_inject::Veto;
use super::readiness::permission_asked;
use crate::services::claude_tui::host_input::HostedPane;
use crate::services::session_host::{HerdrTarget, HostError};

pub trait CodexPane: HostedPane {
    fn asks_approval(&self) -> Result<bool, HostError>;
    fn admit(&self, _rollout: &Path) -> Result<(), Veto> {
        self.alive().then_some(()).ok_or(Veto::PaneUnavailable)
    }
}

impl CodexPane for HerdrTarget {
    fn asks_approval(&self) -> Result<bool, HostError> {
        Ok(self.window_title()?.is_some_and(|title| asks(&title)))
    }

    fn admit(&self, rollout: &Path) -> Result<(), Veto> {
        match awaits_answer(self, self.execution_nonce(), rollout) {
            Ok(false) => Ok(()),
            Ok(true) => Err(Veto::Modal),
            Err(_) => Err(Veto::PaneUnavailable),
        }
    }
}

fn asks(title: &str) -> bool {
    title.contains("Action Required")
}

pub(crate) fn started(target: &HerdrTarget) -> bool {
    matches!(target.window_title(), Ok(Some(title)) if !title.is_empty() && !asks(&title))
}

pub fn awaits_answer(pane: &dyn CodexPane, nonce: &str, rollout: &Path) -> Result<bool, HostError> {
    Ok(pane.asks_approval()? || permission_asked(rollout, nonce))
}
