//! Test seams for the Discord injection hook: a per-channel gate, and what each message met.

use std::collections::HashMap;
use std::sync::Mutex;

use super::{Gate, InjectAttempt};

static OPEN: std::sync::LazyLock<Mutex<HashMap<u64, usize>>> =
    std::sync::LazyLock::new(Default::default);
/// Per message: hook entries past the gate, promotion answers and attempt results.
static SEEN: Mutex<Option<HashMap<u64, Seen>>> = Mutex::new(None);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Seen {
    pub(crate) offers: usize,
    pub(crate) promotions: Vec<bool>,
    pub(crate) outcomes: Vec<String>,
}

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

fn record(message: u64, note: impl FnOnce(&mut Seen)) {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    note(
        seen.get_or_insert_with(HashMap::new)
            .entry(message)
            .or_default(),
    );
}

/// What the hook met for `message` so far.
pub(crate) fn seen(message: u64) -> Seen {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.as_ref()
        .and_then(|seen| seen.get(&message))
        .cloned()
        .unwrap_or_default()
}

pub(super) fn note_offer(message: u64) {
    record(message, |seen| seen.offers += 1);
}

pub(super) fn note_promotion(message: u64, allowed: bool) {
    record(message, |seen| seen.promotions.push(allowed));
}

pub(super) fn note_outcome(message: u64, attempt: &InjectAttempt) {
    let outcome = format!("{attempt:?}");
    record(message, |seen| seen.outcomes.push(outcome));
}
