use std::path::Path;

use super::busy_inject::Veto;
use super::readiness::permission_asked;
use super::warm_followup::evidence;
use crate::services::claude_tui::host_input::HostedPane;
use crate::services::session_host::model::BlockedKind;
use crate::services::session_host::{HerdrTarget, HostError};
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

pub trait CodexPane: HostedPane {
    fn nonce(&self) -> &str;
    fn blocked_on(&self) -> Result<Option<BlockedKind>, HostError>;
    fn asks_approval(&self) -> Result<bool, HostError> {
        Ok(self.blocked_on()?.is_some())
    }
    fn admit(&self, rollout: &Path) -> Result<(), Veto> {
        self.alive().then_some(()).ok_or(Veto::PaneUnavailable)?;
        match self.blocked_on() {
            Err(_) => Err(Veto::PaneUnavailable),
            Ok(_) if permission_asked(rollout, self.nonce()) => Err(Veto::Modal),
            Ok(None) => Ok(()),
            Ok(Some(BlockedKind::Question)) if skips_approvals(self.nonce()) => Ok(()),
            Ok(Some(_)) => Err(Veto::Modal),
        }
    }
}

impl CodexPane for HerdrTarget {
    fn nonce(&self) -> &str {
        self.execution_nonce()
    }

    fn blocked_on(&self) -> Result<Option<BlockedKind>, HostError> {
        let asking = self.window_title()?.is_some_and(|title| asks(&title));
        Ok(asking.then_some(BlockedKind::Question))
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
