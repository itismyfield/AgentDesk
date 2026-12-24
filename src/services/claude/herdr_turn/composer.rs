use crate::services::claude::herdr_stop_restored;
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::claude_tui::host_input::{InputRefusal, InputRun, run_herdr};
use crate::services::claude_tui::input::TuiInputAction;
use crate::services::claude_tui::readiness::{self, Expiry};
use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::session_host::HerdrTarget;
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

pub(crate) fn wait_for<T>(
    cancel: Option<&CancelToken>,
    timeout: Duration,
    observe: impl FnMut() -> ControlFlow<T>,
) -> Result<T, WaitStop> {
    crate::services::tui_input::poll::poll_until_deadline(
        Instant::now() + timeout,
        COMPOSER_POLL,
        observe,
        || cancel_requested(cancel).then_some(WaitStop::Cancelled),
        WaitStop::TimedOut,
    )
}

pub(super) fn wait_for_clear(
    session: &str,
    nonce: &str,
    path: &Path,
    cancel: Option<&CancelToken>,
) -> Result<(), InputRun> {
    wait_for(cancel, composer_ready_wait(), || {
        readiness::adopt_awaiting_clear(session, nonce, path)
            .then_some(())
            .map_or(ControlFlow::Continue(()), ControlFlow::Break)
    })
    .map_err(|stop| match stop {
        WaitStop::Cancelled => InputRun::Cancelled { confirmed: 0 },
        WaitStop::TimedOut => InputRun::Refused(InputRefusal::Unknown),
    })
}

pub(super) fn retry_screen(
    session: &str,
    path: &Path,
    awaiting_clear: Option<&str>,
    bound: bool,
) -> Screen {
    let ready = match awaiting_clear {
        Some(nonce) => readiness::clear_wakeable(session, nonce, path),
        None if bound => readiness::followup_target(session, Some(path)),
        None => readiness::observe_restored(session, Some(path)).is_some(),
    };
    if ready {
        Screen::Ready
    } else {
        Screen::Unknown
    }
}

pub(super) fn run_followup(
    session: &str,
    path: &Path,
    target: &HerdrTarget,
    plan: &[TuiInputAction],
    cancel: Option<&CancelToken>,
) -> InputRun {
    if cancel_requested(cancel) {
        return InputRun::Cancelled { confirmed: 0 };
    }
    herdr_stop_restored::clear_settled(path, target);
    let Some(reservation) = readiness::reserve_followup(session, Some(path)) else {
        return InputRun::Refused(InputRefusal::Unknown);
    };
    submit_reserved(reservation, || run_herdr(target, plan, cancel))
}

pub fn run_ready(
    session: &str,
    path: &Path,
    target: &HerdrTarget,
    plan: &[TuiInputAction],
    cancel: Option<&CancelToken>,
) -> InputRun {
    when_idle(session, path, cancel, || {
        herdr_stop_restored::clear_settled(path, target);
        run_herdr(target, plan, cancel)
    })
}

pub(crate) fn when_idle(
    session: &str,
    path: &Path,
    cancel: Option<&CancelToken>,
    send: impl FnOnce() -> InputRun,
) -> InputRun {
    let pre_key_hold = crate::services::claude_tui::owner_input::scope_pre_key_hold_enabled();
    let mut watched = readiness::watched(session, Some(path)).settling_lost_source();
    let mut budget = composer_ready_wait();
    let reservation = loop {
        match wait_for(cancel, budget, || {
            readiness::observe_restored(session, Some(path))
                .and_then(readiness::reserve)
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
    submit_reserved(reservation, send)
}

fn submit_reserved(
    reservation: readiness::Reservation,
    send: impl FnOnce() -> InputRun,
) -> InputRun {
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

#[cfg(test)]
#[path = "composer_tests.rs"]
mod composer_tests;
