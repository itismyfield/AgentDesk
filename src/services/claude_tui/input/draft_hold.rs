//! Automatic writes on a pane that may be protecting a person's draft: each one asks the
//! composer admission first and sends no key when the pane is held.

use super::{
    CancelToken, PROMPT_DRAFT_CLEANUP_CANCEL_TOKEN, PROMPT_READY_TIMEOUT_ERROR_PREFIX,
    PreparationHold, PromptReadinessKind, TuiInputAction, host_input, prompt_draft_cleanup_actions,
    prompt_readiness_snapshot, prompt_readiness_snapshot_from_capture, run_actions,
};
use crate::services::claude_tui::busy_inject::{ComposerOwner, composer_owner_in_session};
use crate::services::claude_tui::composer_lock::{
    DraftGuard, admit_composer_write, guard_draft, with_composer_mutation_lock,
};
use crate::services::claude_tui::startup_dialog::{
    ClaudeStartupDialog, TrustMenu, detect_claude_startup_dialog,
};
use crate::services::session_host::{HostKey, KeyOutcome, PinnedInput, TmuxHost};
use crate::services::tui_input::submission_tmux::guarded::PaneIdentity;
use std::time::Duration;

/// A pane held for draft recovery refuses the write before any key, with an error in the
/// follow-up readiness family that the turn bridge requeues while keeping the session.
pub(super) fn admit_automatic_write(
    session_name: &str,
    readiness: PromptReadinessKind,
) -> Result<(), String> {
    let capture = || host_input::observe_draft(session_name);
    admit_composer_write(session_name, capture)
        .map_err(|_| held_error(session_name, readiness, "draft_recovery_hold"))
}

fn held_error(session: &str, readiness: PromptReadinessKind, reason: &'static str) -> String {
    let detail = format!(
        "{PROMPT_READY_TIMEOUT_ERROR_PREFIX} {} prompt input readiness held; reason={reason}; previous_tui_turn_still_running=false; prompt_marker_detected=true",
        readiness.label()
    );
    super::SubmissionError::Held(super::PreparationHold::before(session, reason, detail))
        .into_legacy()
}

/// Why an automatic write must not type into the composer `capture` shows, if it must not; a
/// person's draft also protects the pane until a later capture sees it gone.
pub(crate) fn composer_refusal(session_name: &str, capture: Option<&str>) -> Option<&'static str> {
    match capture.map(|capture| composer_owner_in_session(session_name, capture)) {
        Some(ComposerOwner::Empty | ComposerOwner::Unread) | None => None,
        Some(ComposerOwner::Person) => {
            guard_draft(session_name, DraftGuard::DraftRestored);
            Some("draft_recovery_hold")
        }
        Some(ComposerOwner::AgentDesk) => Some("agentdesk_prompt_in_composer"),
    }
}

/// The requeued refusal for the composer `capture` shows, logged.
fn held(session_name: &str, readiness: PromptReadinessKind, reason: &'static str) -> String {
    tracing::info!(
        tmux_session_name = session_name,
        readiness = readiness.label(),
        reason,
        "claude_tui follow-up held: the composer contains a draft"
    );
    held_error(session_name, readiness, reason)
}

/// Before clearing a draft the pane text called stranded: only a prompt AgentDesk typed may be
/// cleared (`Ok(true)`), an empty composer needs nothing, anything else refuses as a submit would.
pub(crate) fn stranded_draft_is_ours(
    session_name: &str,
    readiness: PromptReadinessKind,
) -> Result<bool, String> {
    let capture = host_input::observe_draft(session_name);
    match capture
        .as_deref()
        .map(|capture| super::super::busy_inject::composer_owner_in_session(session_name, capture))
    {
        Some(ComposerOwner::Empty | ComposerOwner::Unread) | None => Ok(false),
        Some(ComposerOwner::AgentDesk) => Ok(true),
        Some(ComposerOwner::Person) => {
            guard_draft(session_name, DraftGuard::DraftRestored);
            Err(held(session_name, readiness, "draft_recovery_hold"))
        }
    }
}

/// Clears a stranded draft only while the composer still shows the prompt AgentDesk typed. A
/// person's text holds the input; an unread or empty composer is left untouched without a hold.
pub(super) fn clear_prompt_draft(session_name: &str) {
    let capture = host_input::observe_draft(session_name);
    let snapshot = prompt_readiness_snapshot_from_capture(
        capture.as_deref(),
        host_input::legacy_pane_alive(session_name),
    );
    match capture
        .as_deref()
        .map(|capture| composer_owner_in_session(session_name, capture))
    {
        Some(ComposerOwner::AgentDesk) => {}
        Some(ComposerOwner::Person) => {
            super::guarded_outcome::preparation_held(&PreparationHold::before(
                session_name,
                "cleanup_not_owned",
                "claude tui cleanup held: composer ownership changed".into(),
            ));
            return;
        }
        Some(ComposerOwner::Empty | ComposerOwner::Unread) | None => return,
    }
    let actions = prompt_draft_cleanup_actions(&snapshot);
    if let Err(error) = run_actions(session_name, &actions, PROMPT_DRAFT_CLEANUP_CANCEL_TOKEN) {
        tracing::warn!(
            tmux_session_name = session_name,
            error = %error,
            "failed to clear Claude TUI draft after prompt submit retries"
        );
    }
}

/// One Enter under the composer lock, only while the same dialog shows and the pane takes
/// automatic writes; a pane protecting a person's draft gets no key.
pub(in crate::services::claude_tui) fn dismiss_startup_dialog(
    session_name: &str,
    readiness: PromptReadinessKind,
    dialog: &ClaudeStartupDialog,
    cancel_token: Option<&CancelToken>,
) -> Result<(), String> {
    with_composer_mutation_lock(session_name, || {
        super::check_prompt_cancel(cancel_token)?;
        if admit_automatic_write(session_name, readiness).is_err() {
            return Ok(());
        }
        let shown = prompt_readiness_snapshot(session_name).pane_tail;
        if detect_claude_startup_dialog(&shown).as_ref() != Some(dialog) {
            return Ok(());
        }
        // Under an owner this Enter is the attempt's first key: ready holds first, and the Enter
        // goes pinned, so no later refusal proves the attempt unsent.
        if crate::services::claude_tui::owner_input::active() {
            use crate::services::claude_tui::{busy_inject, owner_input};
            owner_input::ready_payload().map_err(|refusal| format!("{refusal:?}"))?;
            owner_input::keyed();
            let pane = busy_inject::BusyTarget::with_program(session_name, "tmux".into())?;
            return (busy_inject::stash::enter(&pane))
                .then_some(())
                .ok_or_else(|| "owner startup Enter was not applied".into());
        }
        run_actions(session_name, &[TuiInputAction::Enter], cancel_token)
    })
}

pub(in crate::services::claude_tui) fn confirm_workspace_trust(
    session: &str,
    readiness: PromptReadinessKind,
    dialog: &ClaudeStartupDialog,
    menu: &TrustMenu<'_>,
    pin: &PaneIdentity,
    cancel: Option<&CancelToken>,
    settle: Duration,
) -> Result<bool, String> {
    use crate::services::claude_tui::{busy_inject, owner_input};

    with_composer_mutation_lock(session, || {
        super::check_prompt_cancel(cancel)?;
        if admit_automatic_write(session, readiness).is_err() {
            return Ok(false);
        }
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
            let outcome =
                busy_inject::stash::key(&pane, PinnedInput::StartupKey { key, pane: pin });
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
                // The picker can render before Claude starts reading navigation keys.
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
