//! Idle submission keeps focus and stash protection without a screen readiness verdict.
use super::super::busy_inject::screen;

pub fn focus_modal(capture: &str) -> bool {
    let plain = crate::services::codex_tui::input::strip_ansi_escape_sequences(capture);
    let normalized =
        super::super::prompt_readiness::normalize_prompt_readiness_panel_in_capture(&plain);
    super::super::startup_dialog::detect_claude_startup_dialog(&normalized).is_some()
        || screen::measured_modal(capture, &plain)
}

#[cfg(unix)]
pub(crate) fn verified_composer(capture: &str) -> bool {
    use crate::services::tui_input::actor::gate::{PaneVerdict, judge_pane};
    use crate::services::tui_o::shadow::ShadowProvider;

    super::empty_draft(capture)
        && super::super::busy_inject::empty_without_stash(capture)
        && super::super::dialog::dialog_kind(capture).is_none()
        && !focus_modal(capture)
        && judge_pane(ShadowProvider::Claude, capture) == PaneVerdict::Ready
}

#[cfg(unix)]
pub(crate) fn before_paste(
    pane: &super::super::busy_inject::Pane,
    stash_allowed: bool,
) -> Result<bool, super::super::busy_inject::Veto> {
    use super::super::{busy_inject::Veto, owner_input};
    use crate::services::tui_input::submission_tmux::guarded::PaneIdentity;
    if owner_input::active() && owner_input::epoch().is_none() {
        let pin =
            PaneIdentity::observe(pane.target().trim_start_matches('=').trim_end_matches(':'))
                .ok_or(Veto::PaneUnavailable)?;
        owner_input::observe_pin(
            pane.target().trim_start_matches('=').trim_end_matches(':'),
            &pin,
        )
        .map_err(|_| Veto::PaneUnavailable)?;
    }
    if pane
        .ok(&["display-message", "-p", "-t", pane.target(), "#{pane_dead}"])
        .is_none_or(|output| !crate::services::platform::tmux::pane_dead_is_live(&output))
    {
        return Err(Veto::PaneUnavailable);
    }
    let Some(capture) = pane.capture() else {
        return Ok(false);
    };
    if focus_modal(&capture) {
        return Err(Veto::Modal);
    }
    Ok(stash_allowed && screen::parkable(&capture))
}
