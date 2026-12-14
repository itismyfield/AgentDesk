//! Read-only binding access for observers that must neither purge relay state nor wait on it.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BindingPeekBusy;

/// Paths held by runtime readers. Pruning must defer if publication holds the state lock.
pub(crate) fn try_peek_transcript_paths() -> Result<Vec<std::path::PathBuf>, BindingPeekBusy> {
    let state = STATE.try_lock().map_err(|_| BindingPeekBusy)?;
    Ok(state
        .runtime_by_tmux
        .values()
        .filter(|entry| {
            matches!(
                entry.value.runtime_kind,
                RuntimeHandoffKind::ClaudeTui | RuntimeHandoffKind::CodexTui
            )
        })
        .flat_map(|entry| {
            [
                entry.value.output_path.as_str(),
                entry.value.relay_output_path(),
            ]
        })
        .filter(|path| !path.is_empty())
        .map(std::path::PathBuf::from)
        .collect())
}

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

pub fn peek_historical_binding(tmux_session_name: &str) -> Option<Option<TuiRuntimeBinding>> {
    let state = STATE.try_lock().ok()?;
    Some(
        state
            .runtime_by_tmux
            .get(tmux_session_name.trim())
            .map(|entry| entry.value.clone()),
    )
}

/// Preserves the observer's optional lookup when the shared state cannot be locked.
pub fn peek_tmux_runtime_binding(tmux_session_name: &str) -> Option<TuiRuntimeBinding> {
    try_peek_tmux_runtime_binding(tmux_session_name)
        .ok()
        .flatten()
}
