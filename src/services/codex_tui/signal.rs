use std::path::Path;

use super::busy_inject::Veto;
use super::readiness::permission_asked;
use super::warm_followup::evidence;
use crate::services::session_host::{
    HerdrTarget, HostError, HostSessionRef, InteractiveSessionHost,
};
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

fn title(target: &HerdrTarget) -> Result<Option<String>, HostError> {
    target
        .pinned_key_host()
        .window_title(HostSessionRef::herdr_pane(target.pane_id()))
}

fn asks_approval(title: &str) -> bool {
    title.contains("Action Required")
}

pub(crate) fn started(target: &HerdrTarget) -> bool {
    matches!(title(target), Ok(Some(title)) if !title.is_empty() && !asks_approval(&title))
}

pub fn awaits_answer(target: &HerdrTarget, rollout: &Path) -> Result<bool, HostError> {
    Ok(title(target)?.is_some_and(|title| asks_approval(&title))
        || permission_asked(rollout, target.execution_nonce()))
}

fn skips_approvals(nonce: &str) -> bool {
    execution_context("codex", nonce)
        .is_ok_and(|launch| evidence::skips_approvals(&launch.tmux_session, nonce))
}

pub fn admit(target: &HerdrTarget, rollout: &Path) -> Result<(), Veto> {
    let nonce = target.execution_nonce();
    match title(target) {
        Err(_) => Err(Veto::PaneUnavailable),
        Ok(_) if permission_asked(rollout, nonce) => Err(Veto::Modal),
        Ok(Some(title)) if asks_approval(&title) && !skips_approvals(nonce) => Err(Veto::Modal),
        Ok(_) => Ok(()),
    }
}
