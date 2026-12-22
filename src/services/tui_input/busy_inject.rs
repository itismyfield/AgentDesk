use super::human_frame::plain_inject as frame;
pub const MAX_INPUT_BYTES: usize = 64 * 1024;
use std::time::{Duration, Instant};
pub struct Timing {
    pub lock_retries: &'static [Duration],
    pub settle: Duration,
    pub confirm_window: Duration,
    pub confirm_poll: Duration,
}

pub const TIMING: Timing = Timing {
    lock_retries: &[
        Duration::ZERO,
        Duration::from_millis(80),
        Duration::from_millis(160),
    ],
    settle: Duration::from_millis(200),
    confirm_window: Duration::from_secs(3),
    confirm_poll: Duration::from_millis(250),
};

pub(crate) fn tmux_names(session: &str, nonce: &str) -> bool {
    !session.is_empty()
        && session
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        && nonce.chars().all(|c| c.is_ascii_alphanumeric())
}
pub(crate) fn validate_frame_and_lock<R>(
    fields: (&str, &str, &str, &str, &str),
    timing: &Timing,
    valid: bool,
    invalid: R,
    contended: R,
    mut attempt: impl FnMut(&str) -> Option<R>,
) -> R {
    let (source, author, name, nonce, body) = fields;
    let text = frame(source, author, name, nonce, body);
    if !valid || body.trim().is_empty() || nonce.is_empty() || text.len() > MAX_INPUT_BYTES {
        return invalid;
    }
    let started = Instant::now();
    for offset in timing.lock_retries {
        std::thread::sleep(offset.saturating_sub(started.elapsed()));
        if let Some(result) = attempt(&text) {
            return result;
        }
    }
    contended
}
