//! Re-read known sources even when their mtime is unchanged; events shorten the wait.
use super::{Source, ledger};
use std::sync::Condvar;
#[cfg(not(any(test, feature = "test-support")))]
use std::time::Duration;

pub(super) fn tick() {
    visit_sources(|session| {
        let _snapshot = super::observe_at(session, super::clock(session), false);
    });
}

pub(super) static CHANGED: Condvar = Condvar::new();
#[cfg(not(any(test, feature = "test-support")))]
const READ_EVERY: Duration = Duration::from_secs(1);
fn visit_sources(mut read: impl FnMut(&str)) {
    let sources: Vec<Source> = ledger().entries.keys().cloned().collect();
    for source in sources {
        read(&source.session);
    }
}
#[cfg(not(any(test, feature = "test-support")))]
pub(super) fn start() {
    static STARTED: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    if *started {
        return;
    }
    let worker = std::thread::Builder::new()
        .name("claude-activity".into())
        .spawn(|| {
            loop {
                let waited = CHANGED
                    .wait_timeout(ledger(), READ_EVERY)
                    .unwrap_or_else(|e| e.into_inner());
                drop(waited);
                tick();
            }
        });
    *started = worker.is_ok();
}
#[cfg(any(test, feature = "test-support"))]
pub(super) fn start() {}
