use super::*;
use crate::services::session_host::{TmuxSourceAuthority, with_tmux_source_authority};
use binding_events::{BindingPersistError, CauseSource, HookSignal, Proposal};
mod adopt_skip;
mod claude_source;
pub use claude_source::exports::*;
mod binding_access;
mod codex_cursor;
pub use codex_cursor::exports::*;
mod codex_policy;
pub(crate) use codex_policy::herdr_bootstrap_pin;
pub use codex_policy::{
    codex_verified_channel_delivery_allowed, codex_verified_channel_requires_proof,
    codex_verified_events_allowed, codex_verified_input_blocked, codex_verified_o_source_allowed,
    codex_verified_requires_proof, codex_verified_requires_proof_under_source_authority,
    codex_verified_source_allowed_under_source_authority,
};
mod codex_hook;
#[cfg(unix)]
pub use binding_access::evict_tmux_mirror_if_current_under_source_authority;
pub use binding_access::register_provider_session;
use binding_access::same_runtime_source;
pub use binding_access::{
    RuntimeObservation, codex_verified_marker_metadata, runtime_binding_for_tmux_session,
    runtime_binding_for_tmux_session_under_source_authority, runtime_bindings_for_kind,
    runtime_observation_under_source_authority,
};
pub mod codex_verified;
#[cfg(test)]
pub(crate) use codex_hook::SHADOW_IO_CALLS;
pub use codex_hook::{
    codex_tui_binding_is_subagent, observe_codex_herdr_hook, observe_codex_hook,
    observe_codex_shadow, register_codex_herdr_placeholder, register_launched_tmux_runtime_binding,
    register_launched_tmux_runtime_binding_under_source_authority,
};
#[cfg(any(test, feature = "test-support"))]
pub use codex_verified::{
    DeliveryPermission as CodexDeliveryPermissionForTests,
    set_permission_for_tests as set_codex_delivery_permission_for_tests,
};
pub use codex_verified::{
    observe_verified_codex_hook, recover_discovered_codex_binding,
    recover_discovered_codex_binding_under_source_authority,
    resolve_registered_claims as resolve_codex_claims,
};
pub mod pane_registration;
pub use adopt_skip::*;
struct RuntimeBindingPublication<'a, 'b> {
    target: &'a mut TuiPromptDedupeState,
    staged: TuiPromptDedupeState,
    previous: Option<TuiRuntimeBinding>,
    providers: std::collections::HashSet<PromptKey>,
    authority: &'a TmuxSourceAuthority<'b>,
}

impl Drop for RuntimeBindingPublication<'_, '_> {
    fn drop(&mut self) {
        let session = self.authority.session();
        let current = self
            .staged
            .runtime_by_tmux
            .get(session)
            .map(|entry| &entry.value);
        let providers = self
            .staged
            .tmux_by_provider_session
            .iter()
            .filter(|(_, entry)| entry.value == session);
        let changed_providers = providers.clone().count() != self.providers.len()
            || providers
                .into_iter()
                .any(|(key, _)| !self.providers.contains(key));
        if changed_providers || !same_runtime_source(self.previous.as_ref(), current) {
            self.authority.invalidate();
        }
        #[cfg(unix)]
        let attached = current
            .filter(|binding| {
                self.previous.as_ref().is_none_or(|previous| {
                    previous.runtime_kind != binding.runtime_kind
                        || previous.session_id != binding.session_id
                        || previous.output_path != binding.output_path
                })
            })
            .filter(|binding| {
                matches!(
                    binding.runtime_kind,
                    RuntimeHandoffKind::ClaudeTui | RuntimeHandoffKind::CodexTui
                ) && !binding.output_path.trim().is_empty()
                    && std::fs::metadata(&binding.output_path).is_ok()
            })
            .filter(|binding| {
                binding.runtime_kind != RuntimeHandoffKind::ClaudeTui
                    || !self
                        .staged
                        .channel_by_tmux
                        .get(session)
                        .is_some_and(|channel| {
                            binding.session_id.as_deref().is_some_and(|id| {
                                binding_events::pending_seq(channel.value, session, id).is_some()
                            })
                        })
            })
            .cloned();
        std::mem::swap(self.target, &mut self.staged);
        #[cfg(unix)]
        if let Some(binding) = attached {
            super::observer_publication::binding_published(session.to_string(), binding);
        }
    }
}

fn with_runtime_binding_state_under_source_authority<R>(
    authority: &TmuxSourceAuthority<'_>,
    operation: impl FnOnce(&mut TuiPromptDedupeState) -> R,
) -> R {
    let tmux_session_name = authority.session();
    #[cfg(test)]
    let _publication = super::state::BindingPublicationHeld::enter();
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    pane_registration::purge_expired_under_authority(&mut state, authority);
    let previous = state
        .runtime_by_tmux
        .get(tmux_session_name)
        .map(|entry| entry.value.clone());
    let providers = state
        .tmux_by_provider_session
        .iter()
        .filter(|(_, entry)| entry.value == tmux_session_name)
        .map(|(key, _)| key.clone())
        .collect();
    let staged = std::mem::take(&mut *state);
    // The cache lock hides staged edits; Drop fences publication, including unwinding.
    let mut publication = RuntimeBindingPublication {
        target: &mut state,
        staged,
        previous,
        providers,
        authority,
    };
    operation(&mut publication.staged)
}

fn with_runtime_binding_authority<R>(
    tmux_session_name: &str,
    operation: impl FnOnce(&mut TuiPromptDedupeState) -> R,
) -> R {
    with_tmux_source_authority(tmux_session_name, |authority| {
        with_runtime_binding_state_under_source_authority(authority, operation)
    })
}

pub fn subscribe_observed_prompts() -> broadcast::Receiver<ObservedTuiPrompt> {
    OBSERVED_PROMPTS.subscribe()
}

/// Find the newest provider-session mapping for this tmux pane without expiring that bridge.
/// Hook buffers use this provider key; callers fall back to the tmux name when absent.
pub fn provider_session_for_tmux(provider: &str, tmux_session_name: &str) -> Option<String> {
    with_dedupe_key(provider, tmux_session_name, |state, key| {
        state
            .tmux_by_provider_session
            .iter()
            .filter(|(promptkey, timed)| {
                promptkey.provider == key.provider && timed.value == key.key
            })
            .max_by_key(|(_, timed)| timed.recorded_at)
            .map(|(promptkey, _)| promptkey.key.clone())
    })
}

pub(crate) fn provider_session_is_registered(provider: &str, provider_session_id: &str) -> bool {
    resolve_tmux_session_name(provider, provider_session_id).is_some()
}

pub fn register_tmux_channel(tmux_session_name: &str, channel_id: u64) {
    let tmux_session_name = tmux_session_name.trim();
    if tmux_session_name.is_empty() || channel_id == 0 {
        return;
    }
    with_tmux_source_authority(tmux_session_name, |authority| {
        register_tmux_channel_under_source_authority(authority, channel_id);
    });
}

pub fn register_tmux_channel_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    channel_id: u64,
) {
    let tmux_session_name = authority.session();
    if tmux_session_name.is_empty() || channel_id == 0 {
        return;
    }
    if tmux_session_name.contains("-dm-") {
        if let Err(error) =
            crate::services::tmux_common::write_tmux_channel_binding_under_source_authority(
                authority, channel_id,
            )
        {
            tracing::warn!(
                tmux_session_name,
                channel_id,
                %error,
                "failed to persist DM tmux channel binding"
            );
        }
    }
    let mut state = live_state();
    if state
        .channel_by_tmux
        .get(tmux_session_name)
        .map(|entry| entry.value)
        != Some(channel_id)
    {
        authority.invalidate();
    }
    state.channel_by_tmux.insert(
        tmux_session_name.to_string(),
        TimedValue {
            value: channel_id,
            recorded_at: Instant::now(),
        },
    );
}

#[cfg(any(test, feature = "test-support"))]
pub fn register_tmux_runtime_binding(tmux_session_name: &str, binding: TuiRuntimeBinding) {
    with_tmux_source_authority(tmux_session_name, |authority| {
        register_tmux_runtime_binding_under_source_authority(authority, binding)
    });
}

#[cfg(any(test, feature = "test-support"))]
pub fn register_tmux_runtime_binding_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    binding: TuiRuntimeBinding,
) -> bool {
    let cause = CauseSource::Observed;
    publish_runtime_binding(authority, binding, None, cause, Record::Stat)
        .is_some_and(Persisted::published)
}

/// Persists the binding event first; nothing is published on failure (`None`) or when a pin refuses.
fn publish_runtime_binding(
    authority: &TmuxSourceAuthority<'_>,
    binding: TuiRuntimeBinding,
    channel_id: Option<u64>,
    cause: CauseSource,
    record: Record,
) -> Option<Persisted> {
    let tmux_session_name = authority.session();
    if tmux_session_name.is_empty() || binding.output_path.trim().is_empty() {
        return None;
    }
    if binding.relay_output_path().trim().is_empty() {
        return None;
    }
    if codex_tui_binding_is_subagent(tmux_session_name, &binding) {
        return None;
    }
    if binding.runtime_kind == RuntimeHandoffKind::CodexTui {
        if !codex_verified::publication_allowed(authority, &binding) {
            return None;
        }
        match codex_verified::current_context(authority) {
            Ok(Some(_)) => {
                if !codex_verified::consumer_allowed(authority, &binding) {
                    return None;
                }
                let binding = codex_cursor::restore(authority, binding).ok()?;
                codex_cursor::persist_after_restore(authority, &binding).ok()?;
                with_runtime_binding_state_under_source_authority(authority, |state| {
                    state.runtime_by_tmux.insert(
                        tmux_session_name.to_owned(),
                        TimedValue {
                            value: binding,
                            recorded_at: Instant::now(),
                        },
                    );
                });
                return Some(Persisted::Logged);
            }
            Err(_) => return None,
            Ok(None) => {}
        }
    }
    let registered_channel = channel_id;
    with_runtime_binding_state_under_source_authority(authority, |state| {
        let channel_id = channel_id.or_else(|| {
            state
                .channel_by_tmux
                .get(tmux_session_name)
                .map(|e| e.value)
        });
        let replaced = state
            .runtime_by_tmux
            .get(tmux_session_name)
            .map(|e| &e.value);
        let proposal =
            Proposal::for_binding(channel_id, tmux_session_name, &binding, replaced, cause);
        if !same_runtime_source(replaced, Some(&binding)) {
            authority.invalidate();
        }
        let persisted = match proposal.map(|proposal| record.persist(&proposal)) {
            Some(Err(error)) => {
                tracing::error!(
                    tmux_session_name,
                    channel_id,
                    %error,
                    "binding event log append failed; runtime binding left unchanged"
                );
                return None;
            }
            Some(Ok(persisted)) if !persisted.published() => return Some(persisted),
            Some(Ok(persisted)) => persisted,
            None => record.unlogged(),
        };
        if registered_channel.is_none() && persisted == Persisted::Logged {
            pane_registration::index_launch(&mut state.tmux_by_provider_session, proposal);
        }
        if let Some(channel_id) = registered_channel {
            state.channel_by_tmux.insert(
                tmux_session_name.to_owned(),
                TimedValue {
                    value: channel_id,
                    recorded_at: Instant::now(),
                },
            );
        }
        state.runtime_by_tmux.insert(
            tmux_session_name.to_string(),
            TimedValue {
                value: binding,
                recorded_at: Instant::now(),
            },
        );
        Some(persisted)
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn register_rehydrated_tmux_runtime_binding(
    provider: &str,
    tmux_session_name: &str,
    channel_id: u64,
    binding: TuiRuntimeBinding,
) -> bool {
    with_tmux_source_authority(tmux_session_name, |authority| {
        let (record, cause) = (Record::Stat, CauseSource::Observed);
        register_rehydrated_under_source_authority(
            authority, provider, channel_id, binding, record, cause,
        )
        .is_some_and(Persisted::published)
    })
}

/// `None` when nothing was published; otherwise what the record left, published only if it says so.
fn register_rehydrated_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    provider: &str,
    channel_id: u64,
    binding: TuiRuntimeBinding,
    record: Record,
    cause: CauseSource,
) -> Option<Persisted> {
    let provider = normalize_provider(provider);
    let tmux_session_name = authority.session();
    if provider.is_empty()
        || tmux_session_name.is_empty()
        || channel_id == 0
        || binding.output_path.trim().is_empty()
        || binding.relay_output_path().trim().is_empty()
    {
        return None;
    }
    if !codex_verified::publication_allowed(authority, &binding) {
        return None;
    }
    let binding = match &record {
        Record::RestoreLogged(source)
            if matches!(
                (provider.as_str(), binding.runtime_kind),
                ("codex", RuntimeHandoffKind::CodexTui) | ("claude", RuntimeHandoffKind::ClaudeTui)
            ) && binding.session_id.as_deref() == Some(source.session_id.as_str())
                && std::path::Path::new(&binding.output_path) == source.path
                && binding_events::codex::source_file_matches(source) =>
        {
            binding
        }
        Record::RestoreLogged(_) => return Some(Persisted::Recheck),
        _ => codex_hook::restored_source(authority, &provider, channel_id, binding)?,
    };
    let session_id = binding.session_id.clone();
    let persisted = publish_runtime_binding(authority, binding, Some(channel_id), cause, record)?;
    if !persisted.published() {
        return Some(persisted);
    }
    let mut state = live_state();
    state.channel_by_tmux.insert(
        tmux_session_name.to_string(),
        TimedValue {
            value: channel_id,
            recorded_at: Instant::now(),
        },
    );
    if let Some(session_id) = session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        state.tmux_by_provider_session.insert(
            PromptKey::new(&provider, session_id),
            TimedValue {
                value: tmux_session_name.to_string(),
                recorded_at: Instant::now(),
            },
        );
    }
    Some(persisted)
}

/// Return the expiry-based channel mirror for diagnostics and rehydration hints.
/// Relay routing uses the authoritative watcher registry instead of this cache.
pub fn owner_channel_for_tmux_session(tmux_session_name: &str) -> Option<u64> {
    let tmux_session_name = tmux_session_name.trim();
    if tmux_session_name.is_empty() {
        return None;
    }
    live_state()
        .channel_by_tmux
        .get(tmux_session_name)
        .map(|entry| entry.value)
}

/// Test-only: reset the entire dedupe state. Crate-visible so sibling modules
/// (e.g. `tui_prompt_relay` regression tests) can isolate the shared
/// prompt-anchor slot under `TEST_LOCK`.
#[cfg(any(test, feature = "test-support"))]
pub fn reset_state_for_tests() {
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    *state = TuiPromptDedupeState::default();
    Instant::reset();
}

/// Test-only: when the runtime binding for `tmux_session_name` was last written.
#[cfg(any(test, feature = "test-support"))]
pub fn runtime_binding_recorded_at_for_tests(tmux_session_name: &str) -> Option<Instant> {
    let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    state
        .runtime_by_tmux
        .get(tmux_session_name)
        .map(|entry| entry.recorded_at)
}

/// Adopt the actual Claude session UUID reported inside a hook payload while
/// retaining the launch-time UUID as a stable hook-routing alias (#4423).
///
/// Claude continuation keeps the tmux process and hook command alive but moves
/// transcript writes to a new `<uuid>.jsonl`.  The hook command therefore still
/// addresses the old UUID while stdin carries the new one.  This update is
/// deliberately limited to an existing ClaudeTui binding reached through the
/// command UUID and to the payload's own transcript, which must pass the Claude
/// source check under the bound transcript's projects root; a session the pane
/// left comes back only on a hook published after the pane's last transition.
pub(crate) fn adopt_claude_continuation_session(
    command_session_id: &str,
    payload_session_id: &str,
    hook: &HookSignal,
) -> Result<Option<(String, String)>, BindingPersistError> {
    adopt_claude_continuation_explained(command_session_id, payload_session_id, hook)
        .map(|(adopted, _)| adopted)
}

/// `failure` is set only when the adoption was decided but its binding event could not be persisted.
/// `skip` names why nothing was adopted or logged; each check below sets it before it can return.
/// `previous` is the session the pane was bound to when this hook moved it on.
fn adopt_continuation(
    command_session_id: &str,
    payload_session_id: &str,
    hook: &HookSignal,
    refresh: bool,
    failure: &mut Option<BindingPersistError>,
    skip: &mut Option<AdoptSkip>,
    previous: &mut Option<String>,
) -> Option<(String, String)> {
    let command_session_id = command_session_id.trim();
    let payload_session_id = payload_session_id.trim();
    *skip = Some(AdoptSkip::PayloadNotUuid);
    let same = command_session_id == payload_session_id;
    if command_session_id.is_empty()
        || payload_session_id.is_empty()
        || same
        || uuid::Uuid::parse_str(payload_session_id).is_err()
    {
        return None;
    }
    *skip = Some(AdoptSkip::PayloadPathMissing);
    let payload_path = hook.transcript_path.as_deref().map(str::trim);
    let payload_path = PathBuf::from(payload_path.filter(|path| !path.is_empty())?);
    // Up to 1 MiB of first line is read before the binding state is locked.
    let opened = crate::services::claude_tui::source_verify::observe_transcript(&payload_path);

    let mut state = live_state();
    let command_key = PromptKey::new("claude", command_session_id);
    let (tmux_session_name, binding) = AdoptSkip::bound_pane(&state, &command_key, skip)?;
    *skip = Some(AdoptSkip::NotClaudeTui);
    if binding.value.runtime_kind != RuntimeHandoffKind::ClaudeTui {
        return None;
    }
    *skip = Some(AdoptSkip::MalformedBindingPath);
    let old_output_path = PathBuf::from(&binding.value.output_path);
    // Projects root of the account this pane launched under, not the receiver's own.
    let root = old_output_path.parent()?.parent()?;
    let new_output_path =
        crate::services::claude_tui::source_verify::normalize_payload_path(root, &payload_path);
    let (candidate, replaced) = (new_output_path.display().to_string(), binding.value.clone());
    let hook = &HookSignal {
        transcript_path: Some(candidate.clone()),
        ..hook.clone()
    };
    let channel_id = state
        .channel_by_tmux
        .get(&tmux_session_name)
        .map(|e| e.value);
    let proposal = channel_id.filter(|id| *id != 0).map(|channel_id| Proposal {
        channel_id,
        provider: "claude",
        tmux_session: &tmux_session_name,
        session_id: Some(payload_session_id),
        path: &candidate,
        replaced: Some((&replaced.output_path, replaced.session_id.as_deref())),
        cause: CauseSource::Hook(hook.cause()),
        hook: Some(hook),
    });
    let judged = claude_source::Candidate {
        proposal,
        tmux_session: &tmux_session_name,
        bound: &replaced,
        root,
        command_session_id,
        payload_session_id,
        hook,
        opened: &opened,
    };
    if !judged.judge(failure, skip, refresh) {
        return None;
    }
    let new_output_path = candidate;
    let same_session = binding.value.session_id.as_deref() == Some(payload_session_id)
        && binding.value.output_path == new_output_path;
    if same_session {
        // Subsequent hooks still carry the launch-time query UUID. Do not reset
        // the already-adopted continuation cursor to zero on every event.
        //
        // #5188 (P1-A): but DO refresh the adopted-session authority. This is
        // the branch every hook after the first one takes, so leaving it out
        // made the authority a write-once fact tied to a single instant instead
        // of a standing statement about what this pane is running now.
        super::session_rotation::record_hook_adopted_claude_session_id(
            &tmux_session_name,
            payload_session_id,
        );
        state.tmux_by_provider_session.insert(
            PromptKey::new("claude", payload_session_id),
            TimedValue {
                value: tmux_session_name.clone(),
                recorded_at: Instant::now(),
            },
        );
        state.tmux_by_provider_session.insert(
            command_key,
            TimedValue {
                value: tmux_session_name.clone(),
                recorded_at: Instant::now(),
            },
        );
        return Some((tmux_session_name, new_output_path));
    }

    let binding = state.runtime_by_tmux.get_mut(&tmux_session_name)?;
    *previous = claude_source::switch_transcript(
        &tmux_session_name,
        binding,
        payload_session_id,
        &new_output_path,
    );
    state.tmux_by_provider_session.insert(
        PromptKey::new("claude", payload_session_id),
        TimedValue {
            value: tmux_session_name.clone(),
            recorded_at: Instant::now(),
        },
    );
    // The running Claude process can cache the launch-time hook command even
    // after its settings artifact is rewritten. Keep that observed command
    // identity newest for future waits until dcserver rehydration establishes
    // the persisted payload UUID as the sole mapping.
    state.tmux_by_provider_session.insert(
        command_key,
        TimedValue {
            value: tmux_session_name.clone(),
            recorded_at: Instant::now(),
        },
    );
    Some((tmux_session_name, new_output_path))
}

pub fn clear_tmux_runtime_binding(tmux_session_name: &str) -> bool {
    let tmux_session_name = tmux_session_name.trim();
    if tmux_session_name.is_empty() {
        return false;
    }
    with_runtime_binding_authority(tmux_session_name, |state| {
        let removed_runtime = state.runtime_by_tmux.remove(tmux_session_name).is_some();
        pane_registration::forget_restore_scope(state, tmux_session_name);
        let removed_provider_sessions =
            state.remove_provider_session_mappings_for_tmux(tmux_session_name);
        removed_runtime || removed_provider_sessions
    })
}

/// Forget both runtime and channel mirrors for an independently judged dead pane.
/// Return whether anything was removed; legitimate later registration can recreate the mirrors.
pub fn evict_dead_tmux_mirror(tmux_session_name: &str) -> bool {
    let tmux_session_name = tmux_session_name.trim();
    if tmux_session_name.is_empty() {
        return false;
    }
    with_runtime_binding_authority(tmux_session_name, |state| {
        remove_tmux_mirror(state, tmux_session_name)
    })
}

fn remove_tmux_mirror(state: &mut TuiPromptDedupeState, tmux_session_name: &str) -> bool {
    let runtime = state.runtime_by_tmux.remove(tmux_session_name).is_some();
    pane_registration::forget_restore_scope(state, tmux_session_name);
    let channel = state.channel_by_tmux.remove(tmux_session_name).is_some();
    let sessions = state.remove_provider_session_mappings_for_tmux(tmux_session_name);
    runtime || channel || sessions
}

#[cfg(any(test, feature = "test-support"))]
pub fn advance_tmux_runtime_binding_offset(
    tmux_session_name: &str,
    output_path: &str,
    last_offset: u64,
) -> bool {
    let tmux_session_name = tmux_session_name.trim();
    if tmux_session_name.is_empty() || output_path.trim().is_empty() {
        return false;
    }
    with_tmux_source_authority(tmux_session_name, |authority| {
        advance_tmux_runtime_binding_offset_under_source_authority(
            authority,
            output_path,
            last_offset,
        )
    })
}
