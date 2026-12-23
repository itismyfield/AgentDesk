use std::ops::ControlFlow;
use std::time::{Duration, Instant};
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
