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
