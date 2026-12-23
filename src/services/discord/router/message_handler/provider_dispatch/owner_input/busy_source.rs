//! The transcript a busy front registers with: the running turn's native source as its host
//! proved it, read before the front's registration is observed.
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;

/// The transcript path and native session a busy front on `session` registers with, owned.
pub(super) fn live_source(
    provider: &ProviderKind,
    host: &TurnHost,
    session: &str,
    row: &InflightTurnState,
) -> Option<(String, Option<String>)> {
    if let Some(bound) = bound_codex_herdr(provider, host, session) {
        return Some(bound);
    }
    row.output_path
        .as_ref()
        .map(|path| (path.clone(), row.session_id.clone()))
}

/// A Bound Herdr Codex row reads the binding its attach proved names the new source, so a binding
/// a clear left is never read; its row path stays empty until the turn ends, and tmux keeps it.
pub(super) fn bound_codex_herdr(
    provider: &ProviderKind,
    host: &TurnHost,
    session: &str,
) -> Option<(String, Option<String>)> {
    let TurnHost::Hosted(plan) = host else {
        return None;
    };
    if *provider != ProviderKind::Codex || bound_herdr(plan).is_none() {
        return None;
    }
    let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session)
        .filter(|binding| binding.runtime_kind == RuntimeHandoffKind::CodexTui)
        .filter(|binding| !binding.output_path.trim().is_empty())?;
    let native = binding
        .session_id
        .filter(|native| !native.trim().is_empty())?;
    Some((binding.output_path, Some(native)))
}
