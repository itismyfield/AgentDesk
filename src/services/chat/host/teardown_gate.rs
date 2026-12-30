use std::sync::Arc;

use crate::domain::ids::ChannelId;

use super::SharedData;
use super::status::HealthRegistry;
use crate::domain::provider::ProviderKind;

pub async fn runtime_target_holds(
    shared: &SharedData,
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
    if token
        .turn_nonce()
        .is_none_or(|nonce| nonce.trim().is_empty())
    {
        return false;
    }
    if token.tmux_session_name().is_some() || token.hosted_interrupt_state().is_some() {
        return false;
    }
    token.captured_child_process().is_some_and(|process| {
        process
            .identity
            .is_some_and(|identity| identity.matches(process.pid))
    })
}

pub async fn idle_runtime(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel_id: ChannelId,
    project_token_hash: Option<&str>,
) -> Option<Arc<SharedData>> {
    let shared = match project_token_hash {
        Some(hash) => {
            let runtimes = registry.all_shared_for_provider(provider).await;
            let mut matches = runtimes
                .into_iter()
                .filter(|shared| shared.token_hash == hash);
            let owner = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            owner
        }
        None => {
            registry
                .shared_for_provider_on_channel(provider, channel_id)
                .await?
        }
    };
    let idle = match shared.mailbox_peek(channel_id) {
        Some(actor) => matches!(actor.cancel_token().await, Ok(None)),
        None => true,
    };
    let idle = idle
        && !super::host_defer_gate::nameless_channel_deferred(&shared, provider, channel_id.get())
            .await;
    idle.then_some(shared)
}

pub async fn nameless_runtime_teardown(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel_id: ChannelId,
    caller: &str,
) -> Option<Arc<SharedData>> {
    let shared = registry
        .shared_for_provider_on_channel(provider, channel_id)
        .await?;
    if super::host_defer_gate::nameless_channel_deferred(&shared, provider, channel_id.get()).await
        || !runtime_target_holds(&shared, channel_id, None).await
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
#[path = "teardown_gate/test_support.rs"]
pub mod test_support;
