//! Runtime projections are checked after releasing the cache lock.

use super::*;
use crate::services::session_host::{
    TmuxSourceAuthority, current_tmux_owner_marker, with_tmux_source_authority,
};

pub(super) fn same_runtime_source(
    left: Option<&TuiRuntimeBinding>,
    right: Option<&TuiRuntimeBinding>,
) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            left.runtime_kind == right.runtime_kind
                && left.output_path == right.output_path
                && left.relay_output_path == right.relay_output_path
                && left.input_fifo_path == right.input_fifo_path
                && left.session_id == right.session_id
        }
        (None, None) => true,
        _ => false,
    }
}

/// Raw diagnostic state; `Present` also passed a read-only source permission check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeObservation {
    Missing,
    Expired(TuiRuntimeBinding),
    Withheld(TuiRuntimeBinding),
    Present(TuiRuntimeBinding),
}

/// Observes without TTL purge, refresh, publication or reacquiring the caller's source authority.
pub fn runtime_observation_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
) -> RuntimeObservation {
    let raw = {
        let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        state.runtime_by_tmux.get(authority.session()).map(|entry| {
            (
                entry.value.clone(),
                entry.recorded_at.elapsed() > SESSION_MAPPING_TTL,
            )
        })
    };
    match raw {
        None => RuntimeObservation::Missing,
        Some((binding, true)) => RuntimeObservation::Expired(binding),
        Some((binding, false)) if observation_allowed(authority, &binding) => {
            RuntimeObservation::Present(binding)
        }
        Some((binding, false)) => RuntimeObservation::Withheld(binding),
    }
}

fn observation_allowed(authority: &TmuxSourceAuthority<'_>, binding: &TuiRuntimeBinding) -> bool {
    use super::super::binding_context::{self, SpawnNonceMarker};

    if binding.runtime_kind != RuntimeHandoffKind::CodexTui {
        return true;
    }
    let SpawnNonceMarker::Known(nonce) =
        binding_context::observe_spawn_nonce_marker(authority.session())
    else {
        return false;
    };
    let Ok(context) = binding_context::execution_context("codex", &nonce) else {
        return false;
    };
    if context.tmux_session != authority.session()
        || context.owner_runtime_root != current_tmux_owner_marker()
    {
        return false;
    }
    match context.source_policy.as_deref() {
        Some("shadow") => true,
        _ => context.codex_herdr_source(),
    }
}

pub fn register_provider_session(
    provider: &str,
    provider_session_id: &str,
    tmux_session_name: &str,
) {
    let provider_session_id = provider_session_id.trim();
    let tmux_session_name = tmux_session_name.trim();
    if provider_session_id.is_empty() || tmux_session_name.is_empty() {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    state.purge_expired();
    state.tmux_by_provider_session.insert(
        PromptKey::new(provider, provider_session_id),
        TimedValue {
            value: tmux_session_name.to_string(),
            recorded_at: Instant::now(),
        },
    );
}

pub fn runtime_binding_for_tmux_session(tmux_session_name: &str) -> Option<TuiRuntimeBinding> {
    let tmux_session_name = tmux_session_name.trim();
    if tmux_session_name.is_empty() {
        return None;
    }
    with_tmux_source_authority(tmux_session_name, |authority| {
        runtime_binding_for_tmux_session_under_source_authority(authority)
    })
}

pub fn runtime_binding_for_tmux_session_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
) -> Option<TuiRuntimeBinding> {
    let tmux_session_name = authority.session();
    with_runtime_binding_state_under_source_authority(authority, |state| {
        state
            .runtime_by_tmux
            .get(tmux_session_name)
            .map(|entry| entry.value.clone())
    })
}

pub fn runtime_bindings_for_kind(
    runtime_kind: RuntimeHandoffKind,
) -> Vec<(String, TuiRuntimeBinding)> {
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    state.purge_expired();
    state
        .runtime_by_tmux
        .iter()
        .filter(|(_, entry)| {
            entry.value.runtime_kind == runtime_kind
                && entry.recorded_at.elapsed() <= SESSION_MAPPING_TTL
        })
        .map(|(tmux_session_name, entry)| (tmux_session_name.clone(), entry.value.clone()))
        .collect()
}

/// Removes the mirror only if its binding and channel still match the caller's snapshot.
#[cfg(unix)]
pub fn evict_tmux_mirror_if_current_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    binding: Option<&TuiRuntimeBinding>,
    channel: Option<u64>,
) -> Option<bool> {
    let name = authority.session();
    with_runtime_binding_state_under_source_authority(authority, |state| {
        if state.runtime_by_tmux.get(name).map(|entry| &entry.value) != binding
            || state.channel_by_tmux.get(name).map(|entry| entry.value) != channel
        {
            return None;
        }
        Some(remove_tmux_mirror(state, name))
    })
}
