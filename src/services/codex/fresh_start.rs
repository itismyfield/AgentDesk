//! Writer admission supplied by the channel policy at the provider launch boundary.

use std::sync::OnceLock;

type Refusal = fn(u64) -> Option<&'static str>;

struct Checks {
    writer: Refusal,
    tmux: Refusal,
}

static CHECKS: OnceLock<Checks> = OnceLock::new();

pub(crate) fn install(writer: Refusal, tmux: Refusal) {
    let _ = CHECKS.set(Checks { writer, tmux });
}

/// Herdr bootstrap requires a hosted writer claim even before the first actor is ready.
pub(crate) fn writer_refusal(channel: u64) -> Option<&'static str> {
    CHECKS
        .get()
        .map_or(Some("host_missing"), |checks| (checks.writer)(channel))
}

/// The runtime judges whether tmux creation needs writer admission for this channel.
#[cfg(unix)]
pub(super) fn tmux_writer_refusal(channel: u64) -> Option<&'static str> {
    CHECKS.get().and_then(|checks| (checks.tmux)(channel))
}
