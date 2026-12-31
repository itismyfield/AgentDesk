use std::path::Path;

use super::busy_inject::Veto;
use super::readiness::permission_asked;
use super::warm_followup::evidence;
use crate::services::claude_tui::host_input::HostedPane;
use crate::services::session_host::HostError;
use crate::services::session_host::model::{BlockedKind, Osc7501Record};
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

pub trait CodexPane: HostedPane {
    fn nonce(&self) -> &str;
    fn blocked_on(&self) -> Result<Option<Osc7501Record>, HostError>;
    fn asks_approval(&self) -> Result<bool, HostError> {
        Ok(self.blocked_on()?.is_some())
    }
    fn menu_open(&self) -> bool {
        false
    }
    fn admit_text(&self, rollout: &Path) -> Result<(), Veto> {
        self.admit(rollout)?;
        (!self.menu_open()).then_some(()).ok_or(Veto::Modal)
    }
    fn admit(&self, rollout: &Path) -> Result<(), Veto> {
        self.alive().then_some(()).ok_or(Veto::PaneUnavailable)?;
        match self.blocked_on() {
            Err(_) => Err(Veto::PaneUnavailable),
            Ok(_)
                if crate::services::agent_protocol::choice::permission_open(self.nonce())
                    || permission_asked(rollout, self.nonce()) =>
            {
                Err(Veto::Modal)
            }
            Ok(None) => Ok(()),
            Ok(Some(report))
                if report.kind == Some(BlockedKind::Question) && skips_approvals(self.nonce()) =>
            {
                Ok(())
            }
            Ok(Some(_)) => Err(Veto::Modal),
        }
    }
}

fn skips_approvals(nonce: &str) -> bool {
    execution_context("codex", nonce)
        .is_ok_and(|launch| evidence::skips_approvals(&launch.tmux_session, nonce))
}
