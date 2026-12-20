use crate::services::claude::herdr_unanswered_stop::settled_end;
use crate::services::claude_tui::busy_inject::screen::Screen;
use crate::services::claude_tui::host_input::{InputRefusal, InputRun, run_herdr};
use crate::services::claude_tui::input::{
    PromptReadinessSnapshot, TuiInputAction, final_prompt_ready,
};
use crate::services::claude_tui::readiness::{self, Expiry};
use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::session_host::HerdrTarget;
use sha2::{Digest, Sha256};
use std::ops::ControlFlow;
use std::path::Path;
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
    static MODAL_DETAIL: std::cell::Cell<Option<String>> = const { std::cell::Cell::new(None) };
    static TOUCHED: std::cell::RefCell<Option<readiness::Reservation>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn take_modal_detail() -> Option<String> {
    MODAL_DETAIL.take()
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
    if crate::services::tmux_common::tmux_capture_indicates_claude_tui_interactive_modal(&plain) {
        return ControlFlow::Break(false);
    }
    let snapshot = PromptReadinessSnapshot {
        prompt_marker_detected:
            crate::services::tmux_common::tmux_capture_indicates_claude_tui_ready_for_input(&plain),
        tmux_pane_alive: true,
        capture_available: true,
        pane_tail: plain,
    };
    if final_prompt_ready(&snapshot) {
        ControlFlow::Break(true)
    } else {
        ControlFlow::Continue(())
    }
}

pub(super) fn wait_for_clear(
    session: &str,
    nonce: &str,
    path: &Path,
    cancel: Option<&CancelToken>,
) -> Result<(), InputRun> {
    wait_for(cancel, COMPOSER_READY_WAIT, || {
        readiness::adopt_awaiting_clear(session, nonce, path)
            .then_some(())
            .map_or(ControlFlow::Continue(()), ControlFlow::Break)
    })
    .map_err(|stop| match stop {
        WaitStop::Cancelled => InputRun::Cancelled { confirmed: 0 },
        WaitStop::TimedOut => InputRun::Refused(InputRefusal::Unknown),
    })
}

fn check_ready<Proof, Ready>(
    session: &str,
    path: &Path,
    proof: impl FnOnce() -> Option<Proof>,
    capture: impl FnOnce() -> Option<String>,
    admit: impl FnOnce(Proof) -> Option<Ready>,
) -> Option<(Ready, Screen, Option<String>)> {
    let proof = proof()?;
    let pane = capture();
    let ready = admit(proof)?;
    let screen = screen_refusal(session, path, pane.as_deref()).unwrap_or(Screen::Ready);
    Some((ready, screen, pane))
}

pub(super) fn retry_screen(
    session: &str,
    path: &Path,
    awaiting_clear: Option<&str>,
    bound: bool,
    capture: impl FnOnce() -> Option<String>,
) -> Screen {
    let proof = || match awaiting_clear {
        Some(nonce) => readiness::clear_wakeable(session, nonce, path).then_some(()),
        None if bound => readiness::followup_target(session, Some(path)).then_some(()),
        None => readiness::observe_restored(session, Some(path)).map(drop),
    };
    check_ready(session, path, proof, capture, Some)
        .map_or(Screen::Unknown, |((), screen, _)| screen)
}

pub(super) fn run_attached(
    session: &str,
    attached: &super::Attached,
    plan: &[TuiInputAction],
    cancel: Option<&CancelToken>,
) -> InputRun {
    let path = attached.transcript.as_path();
    let target = &attached.target;
    if !attached.bound || attached.awaiting_clear {
        return run_ready(session, path, target, plan, cancel);
    }
    if cancel_requested(cancel) {
        return InputRun::Cancelled { confirmed: 0 };
    }
    use crate::services::claude::herdr_stop_restored;
    let _ = herdr_stop_restored::clear_settled(path, &herdr_stop_restored::pane(target));
    MODAL_DETAIL.set(None);
    let Some(reservation) = readiness::reserve_followup(session, Some(path)) else {
        return InputRun::Refused(InputRefusal::Unknown);
    };
    let pane = target.capture_ansi(-80);
    let screen = screen_refusal(session, path, pane.as_deref()).unwrap_or(Screen::Ready);
    submit_reserved(reservation, screen, pane, session, || {
        run_herdr(target, plan, cancel)
    })
}

pub fn run_ready(
    session: &str,
    path: &Path,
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

/// Readiness comes from the current source; the capture only protects a person's composer.
pub(crate) fn when_idle(
    session: &str,
    path: &Path,
    mut capture: impl FnMut() -> Option<String>,
    cancel: Option<&CancelToken>,
    send: impl FnOnce() -> InputRun,
) -> InputRun {
    let pre_key_hold = crate::services::claude_tui::owner_input::scope_pre_key_hold_enabled();
    let mut watched = readiness::watched(session, Some(path)).settling_lost_source();
    let mut budget = composer_ready_wait();
    MODAL_DETAIL.set(None);
    let (reservation, screen, pane) = loop {
        match wait_for(cancel, budget, || {
            check_ready(
                session,
                path,
                || readiness::observe_restored(session, Some(path)),
                &mut capture,
                readiness::reserve,
            )
            .map_or(ControlFlow::Continue(()), ControlFlow::Break)
        }) {
            Ok(held) => break held,
            Err(WaitStop::Cancelled) => return InputRun::Cancelled { confirmed: 0 },
            Err(WaitStop::TimedOut) => (),
        }
        let cause = match watched.expired() {
            Expiry::Requiet => {
                budget = budget.min(readiness::WINDOW);
                continue;
            }
            Expiry::Unproven(end @ readiness::Unproven::Refused) if !pre_key_hold => {
                let cause = readiness::WaitCause::OwnTurn;
                tracing::info!(session, ?end, ?cause, "herdr composer readiness wait held");
                cause
            }
            Expiry::Unproven(end) => return InputRun::Refused(InputRefusal::Unproven(end)),
            Expiry::Waits(cause) => {
                tracing::info!(session, ?cause, "herdr composer readiness wait held");
                cause
            }
        };
        return InputRun::Refused(InputRefusal::Waits(cause));
    };
    submit_reserved(reservation, screen, pane, session, send)
}

fn submit_reserved(
    reservation: readiness::Reservation,
    screen: Screen,
    pane: Option<String>,
    session: &str,
    send: impl FnOnce() -> InputRun,
) -> InputRun {
    if screen != Screen::Ready {
        reservation.not_sent();
        if let Screen::Modal {
            branch,
            matched_line,
        } = screen
        {
            let capture_hash = format!("{:x}", Sha256::digest(pane.as_deref().unwrap_or_default()));
            let cause = readiness::WaitCause::Modal;
            tracing::info!(session, ?cause, branch, matched_line, %capture_hash, "herdr composer held under a dialog");
            MODAL_DETAIL.set(Some(format!(
                "branch={branch} matched_line={matched_line} capture_hash={capture_hash}"
            )));
            return InputRun::Refused(InputRefusal::Waits(cause));
        }
        return InputRun::Refused(InputRefusal::Unknown);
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

/// A dialog or an interactive modal covers the composer; no key goes under it.
fn screen_refusal(session: &str, path: &Path, pane: Option<&str>) -> Option<Screen> {
    use crate::services::claude_tui::{
        busy_inject::ModalScan,
        dialog::{DialogKind, session_dialog_kind},
        startup_dialog::startup_dialog_at_bottom,
    };
    use crate::services::codex_tui::input::strip_ansi_escape_sequences;
    use crate::services::tmux_common::CLAUDE_TUI_READINESS_SCAN_LINES as SCAN_LINES;
    let pane = pane?;
    if let Some(kind) = session_dialog_kind(session, path, pane) {
        let matched_line = match kind {
            DialogKind::SessionPaused => "Session paused",
            DialogKind::Numbered => "Esc to cancel",
        };
        return Some(Screen::Modal {
            branch: "session_dialog_kind",
            matched_line,
        });
    }
    if let Some(matched_line) =
        startup_dialog_at_bottom(&strip_ansi_escape_sequences(pane), SCAN_LINES)
    {
        return Some(Screen::Modal {
            branch: "startup_dialog_at_bottom",
            matched_line,
        });
    }
    let controls = ModalScan::Submit.measured_controls(pane);
    if let Some(matched_line) = controls.matched_line
        && (crate::services::claude_tui::busy_inject::screen::typed(pane).is_some()
            || settled_end(path).is_none()
            || controls.selector)
    {
        return Some(Screen::Modal {
            branch: "measured_controls",
            matched_line,
        });
    }
    None
}

pub(crate) fn run_exit(target: &HerdrTarget, plan: &[TuiInputAction]) -> InputRun {
    let capture = || target.capture_ansi(-80);
    when_ready_to_exit(capture, None, || run_herdr(target, plan, None))
}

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
