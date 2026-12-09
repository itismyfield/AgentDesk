//! A person's draft and every unreadable or busy composer stay untouched.
use crate::services::claude_tui::busy_inject::{ComposerOwner, composer_owner, draft_sighting};
use crate::services::claude_tui::composer_lock::DraftSighting;
use crate::services::claude_tui::host_input::{InputRefusal, InputRun, run_herdr};
use crate::services::claude_tui::input::{
    PromptReadinessSnapshot, TuiInputAction, final_prompt_ready,
};
use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::session_host::HerdrTarget;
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
    static TOUCHED: std::cell::RefCell<Option<crate::services::claude_tui::readiness::Reservation>> =
        const { std::cell::RefCell::new(None) };
}
/// The reservation this thread's last `when_idle` left with a touched composer, if any.
pub(crate) fn take_touched() -> Option<crate::services::claude_tui::readiness::Reservation> {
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

fn observation(capture: Option<&str>, exit: bool) -> ControlFlow<bool> {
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
        || crate::services::tmux_common::tmux_capture_indicates_claude_tui_interactive_modal(&plain)
    {
        return ControlFlow::Break(false);
    }
    let snapshot = PromptReadinessSnapshot {
        prompt_marker_detected:
            crate::services::tmux_common::tmux_capture_indicates_claude_tui_ready_for_input(&plain),
        prompt_draft_detected: owner != ComposerOwner::Empty,
        tmux_pane_alive: true,
        capture_available: true,
        pane_tail: plain.clone(),
    };
    if final_prompt_ready(&snapshot) {
        // An `/exit` also leaves a draft stashed under an empty composer behind.
        ControlFlow::Break(!exit || draft_sighting(pane) == DraftSighting::Settled)
    } else {
        ControlFlow::Continue(())
    }
}

/// S1, a restart proof's screen: the prompt marker, an empty composer, no modal and no live turn.
/// A stale MCP auth banner is no veto: the pane already finished a turn on this source.
pub fn restored_screen_idle(pane: &str) -> bool {
    let plain = crate::services::codex_tui::input::strip_ansi_escape_sequences(pane);
    let plain =
        crate::services::claude_tui::prompt_readiness::normalize_prompt_readiness_panel_in_capture(
            &plain,
        );
    use crate::services::tmux_common as screen;
    composer_owner(pane) == ComposerOwner::Empty
        && !screen::tmux_capture_indicates_claude_tui_interactive_modal(&plain)
        && screen::tmux_capture_indicates_claude_tui_ready_for_input(&plain)
        && !screen::tmux_capture_indicates_claude_tui_busy(&plain)
}

/// A dialog open at the bottom of the pane, a permission prompt among them: a question, at least
/// two numbered choices from `1.`, then its `Esc to cancel` footer with no composer below it.
pub fn dialog_open(pane: &str) -> bool {
    let plain = crate::services::codex_tui::input::strip_ansi_escape_sequences(pane);
    let lines: Vec<&str> = (plain.lines().map(str::trim))
        .filter(|line| !line.is_empty())
        .collect();
    let footer = lines
        .iter()
        .rposition(|line| line.to_ascii_lowercase().contains("esc to cancel"));
    let Some(footer) = footer.filter(|at| lines.len() - at <= 2) else {
        return false;
    };
    let above = &lines[footer.saturating_sub(12)..footer];
    let Some(question) = above.iter().rposition(|line| line.ends_with('?')) else {
        return false;
    };
    // The numbers each choice line opens with, a `❯` cursor aside.
    let numbers: Vec<&str> = (above[question + 1..].iter())
        .filter_map(|line| {
            let line = line.trim_start_matches('\u{276f}').trim_start();
            let (number, rest) = line.split_once(". ")?;
            (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) && !rest.is_empty())
                .then_some(number)
        })
        .collect();
    numbers.len() >= 2
        && numbers[0] == "1"
        && !(lines[footer + 1..].iter()).any(|line| line.starts_with('\u{276f}'))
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
        || target.capture_ansi(-80),
        cancel,
        || run_herdr(target, plan, cancel),
    )
}

pub(super) enum InputBlock {
    Dialog,
    DraftOrModal,
}

/// A visible draft or dialog owns the composer until it is cleared.
pub(super) fn input_block(pane: &str) -> Option<InputBlock> {
    if dialog_open(pane) {
        return Some(InputBlock::Dialog);
    }
    (matches!(
        composer_owner(pane),
        ComposerOwner::Person | ComposerOwner::AgentDesk
    ) || crate::services::tmux_common::tmux_capture_indicates_claude_tui_interactive_modal(pane))
    .then_some(InputBlock::DraftOrModal)
}

/// Resume, compact and terminal evidence can authorize preparation without a capture.
pub(super) fn capture_allows(
    pane: Option<&str>,
    proof: Option<(
        &str,
        &std::path::Path,
        &crate::services::claude_tui::readiness::Proof,
    )>,
) -> bool {
    pane.is_some_and(|pane| {
        crate::services::claude_tui::readiness::empty_draft(pane)
            || composer_owner(pane) == ComposerOwner::Empty
    }) || (pane.is_none_or(crate::services::claude_tui::busy_inject::composer_unreadable)
        && proof.is_some_and(|(session, path, proof)| {
            proof.restart()
                || proof.resumed_or_compacted()
                || crate::services::claude_tui::readiness::observe_terminal_completion(
                    session, path,
                )
        }))
}

/// Readiness comes from the current source; the capture only protects a person's composer.
pub(crate) fn when_idle(
    session: &str,
    path: &std::path::Path,
    mut capture: impl FnMut() -> Option<String>,
    cancel: Option<&CancelToken>,
    send: impl FnOnce() -> InputRun,
) -> InputRun {
    use crate::services::claude_tui::readiness::{self, Expiry};
    let pre_key_hold = crate::services::claude_tui::owner_input::scope_pre_key_hold_enabled();
    let mut watched = readiness::watched(session, Some(path)).settling_lost_source();
    let mut budget = composer_ready_wait();
    let (dialog, mut first) = (std::cell::Cell::new(false), true);
    // A budget that ends on a transcript that only moved runs the same wait in short windows.
    let proof = loop {
        let stop = wait_for(cancel, budget, || {
            let proof = readiness::observe_restored(session, Some(path));
            // Without a proof only the first look reads the screen, for a dialog already open.
            if proof.is_none() && !std::mem::take(&mut first) {
                return ControlFlow::Continue(());
            }
            first = false;
            let pane = capture();
            let settled_stop = proof.is_some() && unread_after_settled_stop(path, pane.as_deref());
            if !settled_stop
                && let Some(block) = pane.as_deref().and_then(input_block)
                && (proof.is_some() || matches!(block, InputBlock::Dialog))
            {
                dialog.set(matches!(block, InputBlock::Dialog));
                return ControlFlow::Break(None);
            }
            let Some(proof) = proof else {
                return ControlFlow::Continue(());
            };
            if !settled_stop && !capture_allows(pane.as_deref(), Some((session, path, &proof))) {
                return ControlFlow::Continue(());
            }
            match readiness::reserve(proof) {
                Some(reservation) => ControlFlow::Break(Some(reservation)),
                None => ControlFlow::Continue(()),
            }
        });
        if !matches!(stop, Err(WaitStop::TimedOut)) {
            break stop;
        }
        // A dialog opened during the wait holds before any settlement.
        if capture().is_some_and(|pane| dialog_open(&pane)) {
            dialog.set(true);
            break Ok(None);
        }
        match watched.expired(&mut capture) {
            Expiry::Requiet => budget = budget.min(readiness::WINDOW),
            Expiry::Unproven(end) if own_turn(end, &mut capture, pre_key_hold) => {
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
    match proof {
        Ok(Some(reservation)) => {
            if !reservation.current() {
                reservation.not_sent();
                return InputRun::Refused(InputRefusal::Unknown);
            }
            let result = send();
            match &result {
                InputRun::Applied => reservation.sent(),
                InputRun::Refused(_) | InputRun::Cancelled { confirmed: 0 } => {
                    reservation.not_sent()
                }
                // A touched composer keeps its reservation for the hold that resolves it.
                _ => TOUCHED.with(|slot| *slot.borrow_mut() = Some(reservation)),
            }
            result
        }
        Err(WaitStop::Cancelled) => InputRun::Cancelled { confirmed: 0 },
        Ok(None) if dialog.get() => {
            let cause = readiness::WaitCause::Modal;
            tracing::info!(session, ?cause, "herdr composer held under a dialog");
            InputRun::Refused(InputRefusal::Waits(cause))
        }
        _ => InputRun::Refused(InputRefusal::Unknown),
    }
}

/// After a settled stop a screen with no composer box to read, absent or broken, is no reason to
/// hold unless a real dialog covers it; leftover confirm text is not one. A read draft stays held.
pub(crate) fn unread_after_settled_stop(path: &std::path::Path, pane: Option<&str>) -> bool {
    use crate::services::claude_tui::busy_inject::composer_unreadable;
    let unread = pane.is_none_or(|pane| composer_unreadable(pane) && !dialog_open(pane));
    unread && crate::services::claude::herdr_unanswered_stop::settled_end(path).is_some()
}

/// Whether an unproven wait saw the session's own turn: its transcript moved, or its screen shows a
/// turn over unchanged bytes. The front then waits for that turn's end instead of ending.
fn own_turn(
    end: crate::services::claude_tui::readiness::Unproven,
    capture: impl FnOnce() -> Option<String>,
    pre_key_hold: bool,
) -> bool {
    use crate::services::claude_tui::readiness::Unproven;
    match end {
        Unproven::Refused => !pre_key_hold,
        Unproven::Retained => capture().is_some_and(|pane| {
            let plain = crate::services::codex_tui::input::strip_ansi_escape_sequences(&pane);
            crate::services::tmux_common::tmux_capture_indicates_claude_tui_busy(&plain)
        }),
        Unproven::Lost => false,
    }
}

/// Sends `/exit` only after its existing composer and stash checks.
pub(crate) fn run_exit(target: &HerdrTarget, plan: &[TuiInputAction]) -> InputRun {
    let capture = || target.capture_ansi(-80);
    when_ready_to_exit(capture, None, || run_herdr(target, plan, None))
}

/// The existing exit wait also refuses a stashed draft.
pub(crate) fn when_ready_to_exit(
    capture: impl FnMut() -> Option<String>,
    cancel: Option<&CancelToken>,
    send: impl FnOnce() -> InputRun,
) -> InputRun {
    ready_then(capture, cancel, true, send)
}

fn ready_then(
    mut capture: impl FnMut() -> Option<String>,
    cancel: Option<&CancelToken>,
    exit: bool,
    send: impl FnOnce() -> InputRun,
) -> InputRun {
    match wait_for(cancel, COMPOSER_READY_WAIT, || {
        observation(capture().as_deref(), exit)
    }) {
        Ok(true) => send(),
        Err(WaitStop::Cancelled) => InputRun::Cancelled { confirmed: 0 },
        Ok(false) | Err(WaitStop::TimedOut) => InputRun::Refused(InputRefusal::Unknown),
    }
}

#[cfg(test)]
#[path = "composer_tests.rs"]
mod composer_tests;
