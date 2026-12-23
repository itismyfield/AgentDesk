use super::*;

#[derive(Clone, Copy)]
pub(super) enum RelayEmissionKind {
    Poll,
    ObservedPrompt,
}

/// Clear the external-input turn lease recorded by
/// [`record_observed_external_turn_lease`] for THIS observation, if it is still
/// the current lease (exact match).
///
/// Used by the `<task-notification>` edit-repeat path (#3075 codex P1 #2): a
/// repeat records a fresh lease before card resolution but then early-returns,
/// skipping the normal bridge-tail / lease-guard cleanup. Without this, that
/// stale non-`Unassigned` lease would block session-bound / bridge-tail delivery
/// (`session_relay_sink::session_bound_external_lease_blocks_delivery`). The
/// exact-match guard means a newer turn that reused the same
/// provider/session/channel after we recorded ours is left untouched.
pub(super) fn clear_observed_external_turn_lease_if_current(
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
    lease: &ExternalInputRelayLease,
) -> bool {
    crate::services::tui_prompt_dedupe::clear_external_input_relay_lease_if_matches(
        &prompt.provider,
        &prompt.tmux_session_name,
        channel_id.get(),
        lease,
    )
}

#[cfg(unix)]
pub(super) fn resolved_codex_idle_relay_binding(
    tmux_session_name: &str,
    channel_id: ChannelId,
) -> Option<crate::services::tui_prompt_dedupe::TuiRuntimeBinding> {
    resolved_codex_idle_relay_binding_inner(tmux_session_name, channel_id, || {})
}

// The body reads the Codex rollout marker and calls the `#[cfg(unix)]`-only
// `codex_tui_rehydrated_binding_from_rollout_path`, so this seam carries the same
// gate as the `resolved_codex_idle_relay_binding` it was extracted out of.
#[cfg(unix)]
fn resolved_codex_idle_relay_binding_inner(
    tmux_session_name: &str,
    channel_id: ChannelId,
    observe_before_register: impl FnOnce(),
) -> Option<crate::services::tui_prompt_dedupe::TuiRuntimeBinding> {
    crate::services::tui_prompt_dedupe::reconcile_rehydrated_tmux_runtime_binding(
        ProviderKind::Codex.as_str(),
        tmux_session_name,
        channel_id.get(),
        observe_before_register,
        |binding| {
            let binding = binding?;
            if binding.runtime_kind != RuntimeHandoffKind::CodexTui {
                return None;
            }
            let Some(marker) = crate::services::codex_tui::session::read_codex_tui_rollout_marker(
                tmux_session_name,
            )
            .filter(|marker| marker.rollout_path.exists()) else {
                return Path::new(&binding.output_path)
                    .exists()
                    .then_some((binding, false));
            };
            if crate::services::codex_tui::rollout_index::rollout_is_subagent(&marker.rollout_path)
            {
                return None;
            }
            let observed_session =
                super::rehydration::codex_marker::codex_rollout_session_id(&marker.rollout_path);
            let session = marker
                .session_id
                .clone()
                .or_else(|| observed_session.clone());
            if session
                .as_ref()
                .zip(observed_session.as_ref())
                .is_some_and(|(a, b)| a != b)
            {
                return None;
            }
            if crate::services::codex_tui::session::codex_tui_rollout_paths_same(
                &marker.rollout_path,
                Path::new(&binding.output_path),
            ) && session == binding.session_id
            {
                // Polling an already published source must not install a restore scope.
                let (source, _file) =
                    crate::services::codex_tui::session::checkpoint::Source::open(
                        tmux_session_name,
                        &marker.rollout_path,
                        session,
                    )
                    .ok()?;
                source.check(tmux_session_name).ok()?;
                if !crate::services::tui_prompt_dedupe::codex_restore_source_current(
                    tmux_session_name,
                    &marker.rollout_path,
                ) {
                    let fresh = codex_tui_rehydrated_binding_from_rollout_path(
                        tmux_session_name,
                        &marker.rollout_path,
                        marker.session_id,
                    )?;
                    return Some((fresh, true));
                }
                return Some((binding, false));
            }
            let fresh = codex_tui_rehydrated_binding_from_rollout_path(
                tmux_session_name,
                &marker.rollout_path,
                marker.session_id,
            )?;
            tracing::info!(
                tmux_session_name = %tmux_session_name,
                channel_id = channel_id.get(),
                stale_output_path = %binding.output_path,
                rollout_path = %fresh.output_path,
                "refreshed Codex TUI direct relay binding from live rollout marker"
            );
            Some((fresh, true))
        },
    )
}

#[cfg(test)]
pub(super) fn record_external_turn_lease_for_output(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    tmux_session_name: &str,
    runtime_kind: RuntimeHandoffKind,
    output_path: &Path,
) -> ExternalInputRelayLease {
    let hosted_source = crate::services::tui_prompt_dedupe::hosted_source::capture(
        provider.as_str(),
        tmux_session_name,
        channel_id.get(),
        output_path,
        None,
    );
    let relay_owner = ExternalInputRelayOwner::BridgeAdapter;
    let lease = ExternalInputRelayLease {
        channel_id: Some(channel_id.get()),
        turn_id: Some(format!("external-{channel_id}-{tmux_session_name}")),
        session_key: Some(super::super::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            provider,
            tmux_session_name,
        )),
        relay_owner,
        runtime_kind: Some(runtime_kind),
        generation:
            crate::services::tui_prompt_dedupe::EXTERNAL_INPUT_RELAY_LEASE_GENERATION_UNRECORDED,
        hosted_source,
    };
    crate::services::tui_prompt_dedupe::record_external_input_turn_lease(
        provider.as_str(),
        tmux_session_name,
        lease,
    )
}

#[cfg(all(test, unix))]
#[path = "relay_ownership/hosted_source_tests.rs"]
mod hosted_source_tests;
