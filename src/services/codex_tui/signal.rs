use std::path::Path;

use super::busy_inject::Veto;
use super::readiness::permission_asked;
use crate::services::claude_tui::host_input::HostedPane;
use crate::services::session_host::HerdrTarget;

/// A pane a Codex input goes to.
pub trait CodexPane: HostedPane {
    /// Whether it takes an input now. A host that types into a blocked session too only has to
    /// run it.
    fn admit(&self, _rollout: &Path) -> Result<(), Veto> {
        self.alive().then_some(()).ok_or(Veto::PaneUnavailable)
    }
}

impl CodexPane for HerdrTarget {
    fn admit(&self, rollout: &Path) -> Result<(), Veto> {
        let title = self.window_title().map_err(|_| Veto::PaneUnavailable)?;
        let asks = title.is_some_and(|title| asks_approval(&title))
            || permission_asked(rollout, self.execution_nonce());
        if asks { Err(Veto::Modal) } else { Ok(()) }
    }
}

fn asks_approval(title: &str) -> bool {
    title.contains("Action Required")
}

pub(crate) fn started(target: &HerdrTarget) -> bool {
    matches!(target.window_title(), Ok(Some(title)) if !title.is_empty() && !asks_approval(&title))
}
