//! A closing or recovery operation's resume notice, given once after its own cleanup and terminal
//! barrier through the existing kickoff (one owner wake for an owned queue); a refusal gives none.
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::SharedData;
use crate::services::discord::shared_state::health_ports::ChannelRuntimeLookup;
use crate::services::provider::ProviderKind;

/// Whether the channel's queue has an installed owner, which only this notice may resume.
pub async fn owned(shared: &SharedData, channel: ChannelId) -> bool {
    #[cfg(unix)]
    return super::ingress::installed(&shared.mailbox(channel)).await == Ok(true);
    #[cfg(not(unix))]
    {
        let _ = (shared, channel);
        false
    }
}

/// Rechecks an installed owner's queued input after a recovery gate opens.
#[cfg(unix)]
pub async fn wake_waiting_owner(shared: &Arc<SharedData>, channel: ChannelId) {
    let Some(mailbox) = shared.mailbox_peek(channel) else {
        return;
    };
    let waiting = mailbox.v2_request(|slot| {
        Ok(slot
            .as_ref()
            .is_some_and(|owner| !owner.snapshot.items.is_empty()))
    });
    if waiting.await == Ok(true) {
        (shared.router_ports.owner_wake)(shared, channel);
    }
}

#[cfg(not(unix))]
pub async fn wake_waiting_owner(_: &Arc<SharedData>, _: ChannelId) {}

/// Tells the channel's queue that the operation named by `reason` released what held it.
pub fn closed(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    reason: &'static str,
) {
    crate::services::discord::queue_io::schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        channel,
        reason,
    );
}

/// An operator repair removed the channel's row: its waiting input is resumed once.
pub async fn repair_cleared_row(
    registry: Option<&impl ChannelRuntimeLookup>,
    provider: &ProviderKind,
    channel_id: u64,
) {
    let channel = ChannelId::new(channel_id);
    let Some(registry) = registry else {
        return;
    };
    if let Some(shared) = registry
        .shared_for_provider_on_channel(provider, channel)
        .await
    {
        closed(&shared, provider, channel, "stale_mailbox_repair");
    }
}
