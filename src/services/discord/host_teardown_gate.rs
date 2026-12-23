use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::SharedData;
use super::shared_state::health_ports::ChannelRuntimeLookup;
use crate::services::provider::ProviderKind;

pub fn expiry_inflight_empty(provider: &ProviderKind, channel: ChannelId) -> bool {
    matches!(
        super::inflight::legacy_channel_state_result(provider, channel.get()),
        Ok(None)
    )
}

pub async fn runtime_target_holds(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    approved: Option<&str>,
) -> bool {
    if approved.is_some() {
        return false;
    }
    let Some(actor) = shared.mailbox_peek(channel_id) else {
        return false;
    };
    let Ok(Some(token)) = actor.cancel_token().await else {
        return false;
    };
    let Some(nonce) = token.turn_nonce().filter(|nonce| !nonce.trim().is_empty()) else {
        return false;
    };
    if token.tmux_session_name().is_some() || token.herdr_interrupt_state().is_some() {
        return false;
    }
    let Ok(inflight) = super::inflight::legacy_channel_state_result(provider, channel_id.get())
    else {
        return false;
    };
    if inflight.as_ref().is_some_and(|row| {
        row.provider != provider.as_str()
            || row.channel_id != channel_id.get()
            || row.tmux_session_name.is_some()
            || row.turn_nonce.as_deref() != Some(nonce)
    }) {
        return false;
    }
    token.captured_child_process().is_some_and(|process| {
        process
            .identity
            .is_some_and(|identity| identity.matches(process.pid))
    })
}

pub async fn idle_runtime(
    registry: &(impl ChannelRuntimeLookup + ?Sized),
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Option<Arc<SharedData>> {
    let shared = registry
        .shared_for_provider_on_channel(provider, channel_id)
        .await?;
    let idle = match shared.mailbox_peek(channel_id) {
        Some(actor) => matches!(actor.cancel_token().await, Ok(None)),
        None => true,
    };
    let idle = idle
        && expiry_inflight_empty(provider, channel_id)
        && !super::host_defer_gate::nameless_channel_deferred(&shared, provider, channel_id.get())
            .await;
    idle.then_some(shared)
}

pub async fn nameless_runtime_teardown(
    registry: &(impl ChannelRuntimeLookup + ?Sized),
    provider: &ProviderKind,
    channel_id: ChannelId,
    caller: &str,
) -> Option<Arc<SharedData>> {
    let shared = registry
        .shared_for_provider_on_channel(provider, channel_id)
        .await?;
    if super::host_defer_gate::nameless_channel_deferred(&shared, provider, channel_id.get()).await
        || !runtime_target_holds(&shared, provider, channel_id, None).await
    {
        tracing::warn!(
            caller,
            channel_id = channel_id.get(),
            "no verified process turn"
        );
        return None;
    }
    Some(shared)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
