use std::path::Path;

use super::busy_inject::Veto;
use super::readiness::permission_asked;
use crate::services::session_host::{
    HerdrTarget, HostError, HostSessionRef, InteractiveSessionHost,
};

pub(crate) fn title(target: &HerdrTarget) -> Result<Option<String>, HostError> {
    target
        .pinned_key_host()
        .window_title(HostSessionRef::herdr_pane(target.pane_id()))
}

pub fn admit(target: &HerdrTarget, rollout: &Path) -> Result<(), Veto> {
    let title = title(target).map_err(|_| Veto::PaneUnavailable)?;
    let asks = title.is_some_and(|title| title.contains("Action Required"))
        || permission_asked(rollout, target.execution_nonce());
    if asks { Err(Veto::Modal) } else { Ok(()) }
}
