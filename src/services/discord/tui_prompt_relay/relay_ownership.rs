use super::*;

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
