//! Test seams for the Discord injection hook: a per-channel gate, and what each message met.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use super::InjectAttempt;

static OPEN: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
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
        open.get_or_insert_with(HashSet::new).remove(&self.0);
    }
}

pub(crate) fn open_gate(channel: u64) -> OpenGate {
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    open.get_or_insert_with(HashSet::new).insert(channel);
    OpenGate(channel)
}

pub(super) fn gate_open(channel: u64, platform_has_flock: bool) -> bool {
    let open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    platform_has_flock && open.as_ref().is_some_and(|open| open.contains(&channel))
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

#[cfg(all(test, unix))]
pub(crate) use super::payload_tests::steer_bot;
