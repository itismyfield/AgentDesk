use crate::services::provider::{CancelToken, cancel_requested};
use std::ops::ControlFlow;
use std::time::{Duration, Instant};
#[derive(Clone, Copy)]
pub(crate) enum WaitStop {
    Cancelled,
    TimedOut,
    Exited,
}
pub(crate) fn wait_for_source<T>(
    cancel: Option<&CancelToken>,
    mut probe: impl FnMut() -> Option<T>,
    mut alive: impl FnMut() -> bool,
    expired: impl Fn(Duration) -> bool,
    mut interval: Duration,
    next: impl Fn(Duration) -> Duration,
) -> Result<T, WaitStop> {
    let started = Instant::now();
    loop {
        if cancel_requested(cancel) {
            return Err(WaitStop::Cancelled);
        }
        if let Some(source) = probe() {
            return Ok(source);
        }
        if !alive() {
            return Err(WaitStop::Exited);
        }
        if expired(started.elapsed()) {
            return Err(WaitStop::TimedOut);
        }
        std::thread::sleep(interval);
        interval = next(interval);
    }
}
pub(crate) fn poll_until_deadline<T, E: Copy>(
    deadline: Instant,
    interval: Duration,
    mut probe: impl FnMut() -> ControlFlow<T>,
    cancelled: impl Fn() -> Option<E>,
    timeout: E,
) -> Result<T, E> {
    loop {
        if let Some(reason) = cancelled() {
            return Err(reason);
        }
        if Instant::now() >= deadline {
            return Err(timeout);
        }
        if let ControlFlow::Break(result) = probe() {
            return Ok(result);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timeout);
        }
        if let Some(reason) = cancelled() {
            return Err(reason);
        }
        std::thread::sleep(interval.min(remaining))
    }
}
