//! Writer admission supplied by the channel policy at the provider launch boundary.

use std::sync::OnceLock;

type Refusal = fn(u64) -> Option<&'static str>;

static WRITER_REFUSAL: OnceLock<Refusal> = OnceLock::new();

pub(crate) fn install(writer: Refusal) {
    let _ = WRITER_REFUSAL.set(writer);
}

/// Herdr bootstrap requires a hosted writer claim even before the first actor is ready.
pub(crate) fn writer_refusal(channel: u64) -> Option<&'static str> {
    WRITER_REFUSAL
        .get()
        .map_or(Some("host_missing"), |refusal| refusal(channel))
}
