use std::path::Path;

use super::busy_inject::Veto;
use super::readiness::permission_asked;
use super::warm_followup::evidence;
use crate::services::claude_tui::host_input::HostedPane;
use crate::services::session_host::{HerdrTarget, HostError};
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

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
        let nonce = self.execution_nonce();
        match self.asks_approval() {
            Err(_) => Err(Veto::PaneUnavailable),
            Ok(_) if permission_asked(rollout, nonce) => Err(Veto::Modal),
            Ok(true) if !skips_approvals(nonce) => Err(Veto::Modal),
            Ok(_) => Ok(()),
        }
    }
}

fn asks(title: &str) -> bool {
    title.contains("Action Required")
}

fn skips_approvals(nonce: &str) -> bool {
    execution_context("codex", nonce)
        .is_ok_and(|launch| evidence::skips_approvals(&launch.tmux_session, nonce))
}

pub(crate) fn started(target: &HerdrTarget) -> bool {
    matches!(target.window_title(), Ok(Some(title)) if !title.is_empty() && !asks(&title))
}

pub fn awaits_answer(pane: &dyn CodexPane, nonce: &str, rollout: &Path) -> Result<bool, HostError> {
    Ok(pane.asks_approval()? || permission_asked(rollout, nonce))
}
