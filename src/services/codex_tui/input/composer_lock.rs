static CODEX_COMPOSER_MUTATION_LOCKS: crate::services::tui_input::locks::KeyedMutexTable =
    crate::services::tui_input::locks::KeyedMutexTable::new();

pub(crate) fn with_composer_mutation_lock<R>(
    session_name: &str,
    operation: impl FnOnce() -> R,
) -> R {
    CODEX_COMPOSER_MUTATION_LOCKS.with_lock(session_name, operation)
}
pub fn try_with_composer_mutation_lock<R>(
    session_name: &str,
    operation: impl FnOnce() -> R,
) -> Option<R> {
    CODEX_COMPOSER_MUTATION_LOCKS.try_with_lock(session_name, operation)
}
