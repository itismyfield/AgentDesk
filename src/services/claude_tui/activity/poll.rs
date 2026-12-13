//! Re-read known sources even when their mtime is unchanged; events shorten the wait.
use super::{LEDGER, Ledger, Source};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

pub(super) static CHANGED: Condvar = Condvar::new();
const READ_EVERY: Duration = Duration::from_secs(1);

pub(super) fn cycle<'a>(
    ledger: &'a Mutex<Ledger>,
    wait: impl FnOnce(MutexGuard<'a, Ledger>, Duration) -> MutexGuard<'a, Ledger>,
    mut read: impl FnMut(&str),
) {
    let lock = || ledger.lock().unwrap_or_else(|e| e.into_inner());
    drop(wait(lock(), READ_EVERY));
    let sources: Vec<Source> = lock().entries.keys().cloned().collect();
    for source in sources {
        read(&source.session);
    }
}

fn observe(session: &str) {
    let _snapshot = super::observe_at(session, super::clock(session), false);
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn tick() {
    cycle(&LEDGER, |state, _| state, observe);
}

fn run() {
    loop {
        cycle(
            &LEDGER,
            |state, delay| {
                CHANGED
                    .wait_timeout(state, delay)
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            },
            observe,
        );
    }
}

pub(super) fn start_with(started: &Mutex<bool>, spawn: impl FnOnce(fn()) -> bool) {
    let mut started = started.lock().unwrap_or_else(|e| e.into_inner());
    if !*started {
        *started = spawn(run);
    }
}

pub(super) fn start() {
    static STARTED: Mutex<bool> = Mutex::new(false);
    let spawn: fn(fn()) -> bool = if cfg!(any(test, feature = "test-support")) {
        |_| true
    } else {
        |work| {
            std::thread::Builder::new()
                .name("claude-activity".into())
                .spawn(work)
                .is_ok()
        }
    };
    start_with(&STARTED, spawn);
}
