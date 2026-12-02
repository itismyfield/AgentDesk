//! Read-only binding access for observers that must neither purge relay state nor wait on it.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BindingPeekBusy;

/// Copies a live binding without purging state; lock contention is distinct from absence.
pub(crate) fn try_peek_tmux_runtime_binding(
    tmux_session_name: &str,
) -> Result<Option<TuiRuntimeBinding>, BindingPeekBusy> {
    let state = match STATE.try_lock() {
        Ok(state) => state,
        Err(std::sync::TryLockError::Poisoned(poison)) => poison.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Err(BindingPeekBusy),
    };
    Ok(state
        .runtime_by_tmux
        .get(tmux_session_name.trim())
        .filter(|entry| entry.recorded_at.elapsed() <= SESSION_MAPPING_TTL)
        .map(|entry| entry.value.clone()))
}

/// Preserves the observer's optional lookup when the shared state cannot be locked.
pub fn peek_tmux_runtime_binding(tmux_session_name: &str) -> Option<TuiRuntimeBinding> {
    try_peek_tmux_runtime_binding(tmux_session_name)
        .ok()
        .flatten()
}

