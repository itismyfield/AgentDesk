//! A person's draft and every unreadable or busy composer stay untouched.
use crate::services::claude_tui::busy_inject::{ComposerOwner, composer_owner, draft_sighting};
use crate::services::claude_tui::composer_lock::DraftSighting;
use crate::services::claude_tui::host_input::{InputRefusal, InputRun, run_herdr};
use crate::services::claude_tui::input::{
    PromptReadinessSnapshot, TuiInputAction, final_prompt_ready,
};
use crate::services::claude_tui::readiness::{self, Expiry};
use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::session_host::HerdrTarget;
use crate::services::tmux_common::tmux_capture_indicates_claude_tui_interactive_modal as interactive_modal;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

const COMPOSER_READY_WAIT: Duration = Duration::from_secs(10);
const COMPOSER_POLL: Duration = Duration::from_millis(200);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static READY_WAIT_FOR_TESTS: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}
/// The first input's readiness budget.
fn composer_ready_wait() -> Duration {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(budget) = READY_WAIT_FOR_TESTS.with(std::cell::Cell::get) {
        return budget;
    }
    COMPOSER_READY_WAIT
}

thread_local! {
    static TOUCHED: std::cell::RefCell<Option<readiness::Reservation>> =
        const { std::cell::RefCell::new(None) };
}
/// The reservation this thread's last `when_idle` left with a touched composer, if any.
pub(crate) fn take_touched() -> Option<readiness::Reservation> {
    TOUCHED.with(|slot| slot.borrow_mut().take())
}

#[derive(Clone, Copy)]
pub(crate) enum WaitStop {
    Cancelled,
    TimedOut,
}

/// Only the provider classifies a screen; cancellation and the polling budget are shared.
pub(crate) fn wait_for<T>(
    cancel: Option<&CancelToken>,
    timeout: Duration,
    mut observe: impl FnMut() -> ControlFlow<T>,
) -> Result<T, WaitStop> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancel_requested(cancel) {
            return Err(WaitStop::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(WaitStop::TimedOut);
        }
        if let ControlFlow::Break(result) = observe() {
            return Ok(result);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(WaitStop::TimedOut);
        }
        if cancel_requested(cancel) {
            return Err(WaitStop::Cancelled);
        }
        std::thread::sleep(remaining.min(COMPOSER_POLL));
    }
}

fn observation(capture: Option<&str>) -> ControlFlow<bool> {
    let Some(pane) = capture else {
        return ControlFlow::Continue(());
    };
    let plain = crate::services::codex_tui::input::strip_ansi_escape_sequences(pane);
    let plain =
        crate::services::claude_tui::prompt_readiness::normalize_prompt_readiness_panel_in_capture(
            &plain,
        );
    let owner = composer_owner(pane);
    if matches!(owner, ComposerOwner::Person | ComposerOwner::AgentDesk)
        || interactive_modal(&plain)
    {
        return ControlFlow::Break(false);
    }
    let snapshot = PromptReadinessSnapshot {
        prompt_marker_detected:
            crate::services::tmux_common::tmux_capture_indicates_claude_tui_ready_for_input(&plain),
        prompt_draft_detected: owner != ComposerOwner::Empty,
        tmux_pane_alive: true,
        capture_available: true,
        pane_tail: plain,
    };
    if final_prompt_ready(&snapshot) {
        // An `/exit` also leaves a draft stashed under an empty composer behind.
        ControlFlow::Break(draft_sighting(pane) == DraftSighting::Settled)
    } else {
        ControlFlow::Continue(())
    }
}

pub fn dialog_open(pane: &str) -> bool {
    crate::services::claude_tui::dialog::dialog_kind(pane).is_some()
}

/// The capture precedes the gated paste; it never clears a draft or confirms a dialog. Only the
/// input a settled stop's own turn left behind, which is no draft, is cleared first.
pub fn run_ready(
    session: &str,
    path: &std::path::Path,
    target: &HerdrTarget,
    plan: &[TuiInputAction],
    cancel: Option<&CancelToken>,
) -> InputRun {
    use crate::services::claude::herdr_stop_restored;
    // A cancelled input reads and sends nothing, this cleanup included.
    if !cancel_requested(cancel) {
        let _ = herdr_stop_restored::clear_settled(path, &herdr_stop_restored::pane(target));
    }
    when_idle(
        session,
        path,
        || read_input_screen(target),
        cancel,
        || run_herdr(target, plan, cancel),
    )
}

/// Readiness comes from the current source; the capture only protects a person's composer.
pub(crate) fn when_idle(
    session: &str,
    path: &std::path::Path,
    mut capture: impl FnMut() -> Option<String>,
    cancel: Option<&CancelToken>,
    send: impl FnOnce() -> InputRun,
) -> InputRun {
    let pre_key_hold = crate::services::claude_tui::owner_input::scope_pre_key_hold_enabled();
    let mut watched = readiness::watched(session, Some(path)).settling_lost_source();
    let mut budget = composer_ready_wait();
    // A budget that ends on a transcript that only moved runs the same wait in short windows.
    let (reservation, pane, verify_composer) = loop {
        match wait_for(cancel, budget, || {
            let Some(proof) = readiness::observe_herdr_input(session, path) else {
                return ControlFlow::Continue(());
            };
            let pane = capture();
            let verify_composer = proof.needs_verified_composer();
            match readiness::reserve(proof) {
                Some(reservation) => ControlFlow::Break((reservation, pane, verify_composer)),
                None => ControlFlow::Continue(()),
            }
        }) {
            Ok(held) => break held,
            Err(WaitStop::Cancelled) => return InputRun::Cancelled { confirmed: 0 },
            Err(WaitStop::TimedOut) => (),
        }
        match watched.expired() {
            Expiry::Requiet => budget = budget.min(readiness::WINDOW),
            Expiry::Unproven(end @ readiness::Unproven::Refused) if !pre_key_hold => {
                let cause = readiness::WaitCause::OwnTurn;
                tracing::info!(session, ?end, ?cause, "herdr composer readiness wait held");
                return InputRun::Refused(InputRefusal::Waits(cause));
            }
            Expiry::Unproven(end) => return InputRun::Refused(InputRefusal::Unproven(end)),
            Expiry::ConfirmedTurn(_) => {
                return InputRun::Refused(InputRefusal::Waits(readiness::WaitCause::Running));
            }
            Expiry::Waits(cause) => {
                tracing::info!(session, ?cause, "herdr composer readiness wait held");
                return InputRun::Refused(InputRefusal::Waits(cause));
            }
        }
    };
    // A box-less or broken screen after a settled stop passes; a read draft still holds.
    if (pane.is_some() || verify_composer)
        && let Some(refusal) = screen_refusal(session, path, path, pane.as_deref(), verify_composer)
    {
        reservation.not_sent();
        if let InputRefusal::Waits(cause) = refusal {
            tracing::info!(session, ?cause, "herdr composer held under a dialog");
        }
        return InputRun::Refused(refusal);
    }
    if !reservation.current() {
        reservation.not_sent();
        return InputRun::Refused(InputRefusal::Unknown);
    }
    let result = send();
    match &result {
        InputRun::Applied => reservation.sent(),
        InputRun::Refused(_) | InputRun::Cancelled { confirmed: 0 } => reservation.not_sent(),
        // A touched composer keeps its reservation for the hold that resolves it.
        _ => TOUCHED.with(|slot| *slot.borrow_mut() = Some(reservation)),
    }
    result
}

pub(super) fn read_input_screen(target: &HerdrTarget) -> Option<String> {
    let recent = target.capture_ansi(-80)?;
    if interactive_modal(&recent)
        && !dialog_open(&recent)
        && readiness::empty_draft(&recent)
        && let Some(visible) = target.capture_ansi(0)
        && readiness::idle::verified_composer(&visible)
    {
        return Some(visible);
    }
    Some(recent)
}

/// A dialog or an interactive modal covers the composer; no key goes under it.
pub(super) fn screen_refusal(
    session: &str,
    watched_path: &std::path::Path,
    clear_path: &std::path::Path,
    pane: Option<&str>,
    verify_composer: bool,
) -> Option<InputRefusal> {
    let modal = pane.is_some_and(|pane| {
        crate::services::claude_tui::dialog::session_dialog_kind(session, watched_path, pane)
            .is_some()
            || interactive_modal(pane)
    });
    if !verify_composer && unread_after_settled_stop(clear_path, pane) {
        return None;
    }
    if modal {
        return Some(InputRefusal::Waits(readiness::WaitCause::Modal));
    }
    if verify_composer && !pane.is_some_and(readiness::idle::verified_composer) {
        return Some(InputRefusal::Unknown);
    }
    matches!(
        composer_owner(pane?),
        ComposerOwner::Person | ComposerOwner::AgentDesk
    )
    .then_some(InputRefusal::Unknown)
}

/// After a settled stop an absent or broken composer box holds nothing unless a dialog or selector
/// covers it; leftover confirm text does not. A read draft stays held.
pub(crate) fn unread_after_settled_stop(path: &std::path::Path, pane: Option<&str>) -> bool {
    use crate::services::claude_tui::busy_inject::composer_unreadable;
    use crate::services::tmux_common::tmux_capture_indicates_claude_tui_selector_open as selector;
    let unread =
        pane.is_none_or(|pane| composer_unreadable(pane) && !dialog_open(pane) && !selector(pane));
    unread && crate::services::claude::herdr_unanswered_stop::settled_end(path).is_some()
}

/// Sends `/exit` only after its existing composer and stash checks.
pub(crate) fn run_exit(target: &HerdrTarget, plan: &[TuiInputAction]) -> InputRun {
    let capture = || target.capture_ansi(-80);
    when_ready_to_exit(capture, None, || run_herdr(target, plan, None))
}

/// The existing exit wait also refuses a stashed draft.
pub(crate) fn when_ready_to_exit(
    mut capture: impl FnMut() -> Option<String>,
    cancel: Option<&CancelToken>,
    send: impl FnOnce() -> InputRun,
) -> InputRun {
    match wait_for(cancel, COMPOSER_READY_WAIT, || {
        observation(capture().as_deref())
    }) {
        Ok(true) => send(),
        Err(WaitStop::Cancelled) => InputRun::Cancelled { confirmed: 0 },
        Ok(false) | Err(WaitStop::TimedOut) => InputRun::Refused(InputRefusal::Unknown),
    }
}

#[cfg(test)]
#[path = "composer_tests.rs"]
mod composer_tests;
