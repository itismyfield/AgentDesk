//! Test seam for the Discord injection hook: a per-channel gate.

use std::collections::HashMap;
use std::sync::Mutex;

use super::Gate;

static OPEN: std::sync::LazyLock<Mutex<HashMap<u64, usize>>> =
    std::sync::LazyLock::new(Default::default);

/// Opens the gate for `channel` until the guard drops.
pub(crate) struct OpenGate(u64);

impl Drop for OpenGate {
    fn drop(&mut self) {
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = open.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.0);
            }
        }
    }
}

pub(crate) fn open_gate(channel: u64) -> OpenGate {
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    *open.entry(channel).or_default() += 1;
    OpenGate(channel)
}

pub(super) fn gate_source(_process: impl FnOnce() -> &'static Gate) -> impl FnOnce() -> Gate {
    || {
        let open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        Gate::Channels(open.keys().copied().collect())
    }
}
