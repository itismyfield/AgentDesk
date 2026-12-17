//! Idle submission keeps focus and stash protection without a screen readiness verdict.
pub use super::super::busy_inject::screen::focus_modal;

#[cfg(unix)]
pub(crate) fn before_paste(
    pane: &crate::services::session_host::BusyTarget,
    stash_allowed: bool,
) -> Result<bool, super::super::busy_inject::Veto> {
    use super::super::{
        busy_inject::{Veto, capture_live, screen},
        owner_input,
    };
    use crate::services::tui_input::submission_tmux::guarded::PaneIdentity;
    if owner_input::active() && owner_input::epoch().is_none() {
        let pin = PaneIdentity::observe(pane.session()).ok_or(Veto::PaneUnavailable)?;
        owner_input::observe_pin(pane.session(), &pin).map_err(|_| Veto::PaneUnavailable)?;
    }
    let Some(capture) = capture_live(pane)? else {
        return Ok(false);
    };
    if focus_modal(&capture) {
        return Err(Veto::Modal);
    }
    Ok(stash_allowed && screen::parkable(&capture))
}
