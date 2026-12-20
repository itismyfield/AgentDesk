//! Per-pane Claude TUI input locks.
//!
//! A session-turn lock serializes full hosted turns, while the composer lock
//! protects only the short snapshot → key mutation → confirmation interval.
//! Keeping them distinct lets an auto `/compact` steer a busy pane without
//! waiting behind a normal turn's readiness phase.

#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::sync::{LazyLock, Mutex};

#[cfg(unix)]
static SESSION_TURN_LOCKS: LazyLock<dashmap::DashMap<String, Arc<Mutex<()>>>> =
    LazyLock::new(dashmap::DashMap::new);

#[cfg(unix)]
static COMPOSER_MUTATION_LOCKS: LazyLock<dashmap::DashMap<String, Arc<Mutex<()>>>> =
    LazyLock::new(dashmap::DashMap::new);

/// Return the turn-lifetime lock for one hosted Claude pane.
#[cfg(unix)]
pub(crate) fn session_turn_lock(tmux_session_name: &str) -> Arc<Mutex<()>> {
    SESSION_TURN_LOCKS
        .entry(tmux_session_name.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Run one narrow composer mutation atomically with other mutations for the
/// same pane. Readiness waits deliberately stay outside this helper so a normal
/// follow-up cannot block a busy-turn `/compact` for its whole wait interval.
#[cfg(unix)]
pub fn with_composer_mutation_lock<R>(tmux_session_name: &str, f: impl FnOnce() -> R) -> R {
    let composer_lock = COMPOSER_MUTATION_LOCKS
        .entry(tmux_session_name.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();
    let _composer_guard = composer_lock
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    f()
}

#[cfg(not(unix))]
pub fn with_composer_mutation_lock<R>(_tmux_session_name: &str, f: impl FnOnce() -> R) -> R {
    f()
}

/// Try the existing composer fence; contention or poison leaves the callback unrun.
#[cfg(unix)]
#[allow(dead_code)]
pub fn try_with_composer_mutation_lock<R>(
    tmux_session_name: &str,
    operation: impl FnOnce() -> R,
) -> Option<R> {
    let composer_lock = COMPOSER_MUTATION_LOCKS
        .try_entry(tmux_session_name.to_string())?
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone();
    let _composer_guard = composer_lock.try_lock().ok()?;
    Some(operation())
}

#[cfg(not(unix))]
#[allow(dead_code)]
pub fn try_with_composer_mutation_lock<R>(
    _tmux_session_name: &str,
    _operation: impl FnOnce() -> R,
) -> Option<R> {
    None
}

mod permit {
    /// A private, non-sendable witness exists only while the actual composer lock is held.
    pub struct ComposerPermit<'a> {
        pub(super) _local: std::marker::PhantomData<(&'a str, std::rc::Rc<()>)>,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use permit::ComposerPermit;
#[cfg(any(test, feature = "test-support"))]
pub use permit::ComposerPermit;

/// Passes a witness only while the same blocking composer fence is held.
pub(crate) fn with_composer_permit<R>(
    session: &str,
    operation: impl for<'a> FnOnce(ComposerPermit<'a>) -> R,
) -> R {
    with_composer_mutation_lock(session, || {
        operation(ComposerPermit {
            _local: std::marker::PhantomData,
        })
    })
}

pub(crate) fn try_with_composer_permit<R>(
    session: &str,
    operation: impl for<'a> FnOnce(ComposerPermit<'a>) -> R,
) -> Option<R> {
    try_with_composer_mutation_lock(session, || {
        operation(ComposerPermit {
            _local: std::marker::PhantomData,
        })
    })
}

#[cfg(all(test, unix))]
mod claude_tui_composer_lock_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const LIVENESS: Duration = Duration::from_secs(10);

    #[test]
    fn try_composer_lock_rejects_held_and_poisoned_lock() {
        let session = format!("composer-try-{}", uuid::Uuid::new_v4());
        let (sent, received) = mpsc::channel();
        let result = with_composer_mutation_lock(&session, || {
            let session = session.clone();
            std::thread::spawn(move || {
                let _ = sent.send(try_with_composer_mutation_lock(&session, || 7));
            });
            received.recv_timeout(LIVENESS)
        });
        assert_eq!(result, Ok(None));
        let _ = std::panic::catch_unwind(|| {
            with_composer_mutation_lock(&session, || panic!("poison composer"));
        });
        assert_eq!(try_with_composer_mutation_lock(&session, || 7), None);
        assert_eq!(with_composer_mutation_lock(&session, || 7), 7);
    }
}
