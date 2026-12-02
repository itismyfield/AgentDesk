//! Persist before waking the watchdog; never stop/start runtimes from their own bridge.
use crate::services::agent_recovery::{self, CheckpointPayload, ObserveInput, RecoveryLease};
use crate::services::discord::{
    SharedData,
    inflight::{InflightTurnIdentity, InflightTurnState},
};
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

pub(super) async fn on_error(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    lease: Option<&RecoveryLease>,
    expected: &InflightTurnIdentity,
    inflight: &InflightTurnState,
    allow_profile_retry: bool,
    any_tool_used: bool,
    partial_response: &str,
    message: &str,
    stderr: &str,
) -> bool {
    if before_start_recovery_blocked(provider, channel, &shared.token_hash, expected, inflight) {
        return false;
    }
    // A profile retry owns dispatch recovery; do not also request an agent takeover.
    if allow_profile_retry
        && try_profile_retry(
            provider,
            channel,
            expected,
            inflight,
            any_tool_used,
            partial_response,
            message,
            stderr,
        )
    {
        return true;
    }
    let Some(lease) = lease else {
        return false;
    };
    let Some(signal) = agent_recovery::trigger_from_error_message(message)
        .or_else(|| agent_recovery::trigger_from_error_message(stderr))
    else {
        return false;
    };
    if !crate::services::discord::inflight::load_inflight_state_read_only(provider, channel.get())
        .is_some_and(|current| {
            expected.matches_state(&current)
                && current.owned_by_turn_nonce(inflight.turn_nonce.as_deref())
        })
    {
        return false;
    }
    let workspace = shared
        .core
        .lock()
        .await
        .sessions
        .get(&channel)
        .and_then(|session| session.current_path.clone());
    let checkpoint = CheckpointPayload::compact(
        &lease.active_writer_agent_id,
        inflight.user_text.chars().take(4000).collect::<String>(),
        partial_response.chars().take(8000).collect::<String>(),
        "",
        Vec::new(),
        "Inspect the inherited workspace and continue the unfinished request.",
        &inflight.user_text,
    );
    match agent_recovery::observe_provider_error(
        lease,
        ObserveInput {
            channel_id: channel.get().to_string(),
            primary_turn_id: inflight.effective_finalizer_turn_id().to_string(),
            signal,
        },
        checkpoint,
        workspace,
    )
    .await
    {
        Ok(true) => agent_recovery::recovery_wakeup(provider).notify_one(),
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(channel_id = channel.get(), error = %error, "provider error recovery not committed; retaining normal error handling")
        }
    }
    false
}

/// Retry only an anchored, unprocessed request. A tool may have committed an
/// external effect even when the provider subsequently reports a limit error.
pub(super) fn profile_retry_eligible(
    request: u64,
    any_tool_used: bool,
    partial_response: &str,
    message: &str,
    stderr: &str,
) -> bool {
    request != 0
        && !any_tool_used
        && partial_response.trim().is_empty()
        && agent_recovery::trigger_from_error_message(message)
            .or_else(|| agent_recovery::trigger_from_error_message(stderr))
            .is_some()
}

pub(super) fn try_profile_retry(
    provider: &ProviderKind,
    channel: ChannelId,
    expected: &InflightTurnIdentity,
    inflight: &InflightTurnState,
    any_tool_used: bool,
    partial_response: &str,
    message: &str,
    stderr: &str,
) -> bool {
    if inflight.turn_source != crate::services::discord::inflight::TurnSource::Managed
        || !profile_retry_eligible(
            inflight.user_msg_id,
            any_tool_used || inflight.any_tool_used,
            partial_response,
            message,
            stderr,
        )
        || !crate::services::discord::inflight::load_inflight_state_read_only(
            provider,
            channel.get(),
        )
        .is_some_and(|current| {
            expected.matches_state(&current)
                && current.owned_by_turn_nonce(inflight.turn_nonce.as_deref())
        })
    {
        return false;
    }
    // A durable agent takeover pins its account and must keep that authority.
    if !matches!(
        agent_recovery::pinned_auth_profile(&channel.get().to_string(), provider, None),
        Ok(None)
    ) {
        return false;
    }
    match crate::services::discord::org_schema::advance_auth_profile(
        provider,
        channel.get(),
        inflight.user_msg_id,
    ) {
        Ok(Some((from, to))) => {
            tracing::info!(provider = provider.as_str(), channel_id = channel.get(), from_profile = %from, to_profile = %to, "retrying unprocessed request with another auth profile");
            true
        }
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(channel_id = channel.get(), %error, "profile fallback unavailable");
            false
        }
    }
}

fn before_start_recovery_blocked(
    provider: &ProviderKind,
    channel: ChannelId,
    token_hash: &str,
    expected: &InflightTurnIdentity,
    inflight: &InflightTurnState,
) -> bool {
    use crate::services::provider::cancel_token_claude_interrupt::{
        herdr_stop_settlement_available, herdr_turn,
    };
    if !herdr_stop_settlement_available() {
        return false;
    }
    let Some((logical, nonce)) = inflight
        .tmux_session_name
        .as_deref()
        .zip(inflight.turn_nonce.as_deref())
    else {
        return false;
    };
    let Some(state) = herdr_turn(logical, nonce) else {
        return crate::services::provider::cancel_token_claude_interrupt::herdr_turn_indexed(
            logical, nonce,
        );
    };
    if state.owner.discord_token_hash != token_hash
        || state.owner.provider != provider.as_str()
        || state.owner.channel_id != channel.get().to_string()
        || !expected.matches_state(inflight)
        || !crate::services::discord::inflight::load_inflight_state_read_only(
            provider,
            channel.get(),
        )
        .is_some_and(|row| {
            expected.matches_state(&row)
                && row.turn_nonce == inflight.turn_nonce
                && row.provider == inflight.provider
                && row.born_generation == inflight.born_generation
        })
    {
        return true;
    }
    state.user_stop.load(std::sync::atomic::Ordering::Acquire)
        || state.closed_probe().unwrap_or(true)
}
