use super::{
    TuiInputAction, prompt_readiness_snapshot, prompt_readiness_snapshot_from_capture, run_actions,
};
use crate::services::claude_tui::{
    composer_lock::with_composer_mutation_lock,
    startup_dialog::{ClaudeStartupDialog, TrustMenu, detect_claude_startup_dialog},
};
use crate::services::provider::CancelToken;
use crate::services::session_host::{HostKey, KeyOutcome, PinnedInput, TmuxHost};
use crate::services::tui_input::submission_tmux::guarded::PaneIdentity;
use std::time::Duration;
pub(in crate::services::claude_tui) fn dismiss_startup_dialog(
    session_name: &str,
    dialog: &ClaudeStartupDialog,
    cancel_token: Option<&CancelToken>,
) -> Result<(), String> {
    with_composer_mutation_lock(session_name, || {
        super::check_prompt_cancel(cancel_token)?;
        let shown = prompt_readiness_snapshot(session_name).pane_tail;
        if detect_claude_startup_dialog(&shown).as_ref() != Some(dialog) {
            return Ok(());
        }
        if crate::services::claude_tui::owner_input::active() {
            use crate::services::claude_tui::{busy_inject, owner_input};
            owner_input::ready_payload().map_err(|refusal| format!("{refusal:?}"))?;
            owner_input::keyed();
            let pane = busy_inject::BusyTarget::with_program(session_name, "tmux".into())?;
            return (busy_inject::keys::enter(&pane))
                .then_some(())
                .ok_or_else(|| "owner startup Enter was not applied".into());
        }
        run_actions(session_name, &[TuiInputAction::Enter], cancel_token)
    })
}

pub(in crate::services::claude_tui) fn confirm_workspace_trust(
    session: &str,
    dialog: &ClaudeStartupDialog,
    menu: &TrustMenu<'_>,
    pin: &PaneIdentity,
    cancel: Option<&CancelToken>,
    settle: Duration,
) -> Result<bool, String> {
    use crate::services::claude_tui::{busy_inject, owner_input};

    with_composer_mutation_lock(session, || {
        super::check_prompt_cancel(cancel)?;
        let pane = busy_inject::BusyTarget::with_program(session, "tmux".into())?;
        let read = || {
            if PaneIdentity::observe(session).as_ref() != Some(pin) {
                return None;
            }
            let capture = TmuxHost.capture_bounded(pane.target(), -80, Duration::from_secs(5))?;
            let tail =
                prompt_readiness_snapshot_from_capture(Some(capture.trim_end()), true).pane_tail;
            (PaneIdentity::observe(session).as_ref() == Some(pin)
                && detect_claude_startup_dialog(&tail).as_ref() == Some(dialog))
            .then_some(tail)
        };
        let send = |key| -> Result<(), String> {
            owner_input::ready_payload().map_err(|refusal| format!("{refusal:?}"))?;
            super::check_prompt_cancel(cancel)?;
            if !crate::services::claude_tui::guarded_outcome::first_key() {
                return Err(super::PROMPT_READY_CANCELLED_ERROR.into());
            }
            #[cfg(unix)]
            let first_owner_key = owner_input::key_attempted() == Some(false);
            owner_input::keyed();
            let outcome = busy_inject::keys::key(&pane, PinnedInput::StartupKey { key, pane: pin });
            #[cfg(unix)]
            if first_owner_key && matches!(outcome, KeyOutcome::Held) {
                owner_input::first_key_held("workspace_trust_key_held");
            }
            match outcome {
                KeyOutcome::Applied => Ok(()),
                _ => Err("Claude workspace trust key was not confirmed".into()),
            }
        };
        let changed =
            || "Claude workspace trust menu or pane changed before confirmation".to_owned();
        let shown = read().ok_or_else(changed)?;
        if TrustMenu::read(&shown).as_ref() != Some(menu) {
            return Err(changed());
        }
        let direction = match menu.selection_order() {
            std::cmp::Ordering::Less => Some(HostKey::Down),
            std::cmp::Ordering::Greater => Some(HostKey::Up),
            std::cmp::Ordering::Equal => None,
        };
        if let Some(direction) = direction {
            send(direction)?;
            std::thread::sleep(settle);
            let shown = read().ok_or_else(changed)?;
            let shown = TrustMenu::read(&shown).ok_or_else(changed)?;
            if &shown == menu {
                return Ok(false);
            }
            if !menu.confirmed_by(&shown) {
                return Err(changed());
            }
        }
        send(HostKey::Enter)?;
        Ok(true)
    })
}
