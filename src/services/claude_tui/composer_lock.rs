#[cfg(unix)]
static COMPOSER_MUTATION_LOCKS: crate::services::tui_input::locks::KeyedMutexTable =
    crate::services::tui_input::locks::KeyedMutexTable::new();

#[cfg(unix)]
pub fn with_composer_mutation_lock<R>(tmux_session_name: &str, f: impl FnOnce() -> R) -> R {
    COMPOSER_MUTATION_LOCKS.with_lock(tmux_session_name, f)
}
#[cfg(not(unix))]
pub fn with_composer_mutation_lock<R>(_tmux_session_name: &str, f: impl FnOnce() -> R) -> R {
    f()
}

#[cfg(unix)]
pub fn try_with_composer_mutation_lock<R>(
    tmux_session_name: &str,
    operation: impl FnOnce() -> R,
) -> Option<R> {
    COMPOSER_MUTATION_LOCKS.wait(tmux_session_name, std::time::Duration::ZERO, operation)
}

#[cfg(not(unix))]
pub fn try_with_composer_mutation_lock<R>(
    _tmux_session_name: &str,
    operation: impl FnOnce() -> R,
) -> Option<R> {
    Some(operation())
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
