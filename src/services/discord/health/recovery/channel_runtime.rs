use super::*;
#[cfg(unix)]
use crate::services::discord::queue_io::waiting_inputs::adopt_waiting_queue;
use crate::services::discord::{
    mailbox_has_blocking_active_turn_or_unreachable, runtime_store,
    schedule_deferred_idle_queue_kickoff, settlement_holds_turn_or_unreadable,
};

use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ProviderMailboxState {
    pub channel_id: u64,
    pub has_cancel_token: bool,
    pub queue_depth: usize,
    pub recovery_started: bool,
    pub holds_input: bool,
}

impl ProviderMailboxState {
    pub fn from_snapshot(
        channel_id: u64,
        snapshot: &crate::services::turn_orchestrator::ChannelMailboxSnapshot,
    ) -> Self {
        Self {
            channel_id,
            has_cancel_token: snapshot.cancel_token.is_some(),
            queue_depth: snapshot.queue_depth(),
            recovery_started: snapshot.recovery_started_at.is_some(),
            holds_input: snapshot.holds_input(),
        }
    }

    pub fn empty(channel_id: u64) -> Self {
        Self {
            channel_id,
            has_cancel_token: false,
            queue_depth: 0,
            recovery_started: false,
            holds_input: false,
        }
    }
}

pub(super) async fn shared_for_provider(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Option<Arc<SharedData>> {
    registry
        .shared_for_provider_on_channel(provider, channel_id)
        .await
}

pub async fn resume_runtime_for_channel(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Option<Arc<SharedData>> {
    shared_for_provider(registry, provider, channel_id).await
}

pub async fn channel_has_active_turn(
    registry: &HealthRegistry,
    provider_name: &str,
    channel_id: ChannelId,
) -> bool {
    let Some(provider) = ProviderKind::from_str(provider_name) else {
        return false;
    };
    let Some(shared) = shared_for_provider(registry, &provider, channel_id).await else {
        return false;
    };
    mailbox_has_blocking_active_turn_or_unreachable(&shared, channel_id).await
        || settlement_holds_turn_or_unreadable(&shared, channel_id).await
}

pub async fn snapshot_pending_queue_state(
    registry: &HealthRegistry,
    provider_name: &str,
    channel_id: ChannelId,
) -> Option<PendingQueueSnapshot> {
    let provider = ProviderKind::from_str(provider_name)?;
    let shared = shared_for_provider(registry, &provider, channel_id).await?;
    snapshot_pending_queue_state_for_shared(&shared, &provider, channel_id).await
}

async fn snapshot_pending_queue_state_for_shared(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Option<PendingQueueSnapshot> {
    let mailbox = shared.mailbox(channel_id);
    let (queue_depth, message_ids) = mailbox
        .v2_request(|slot| {
            Ok(slot.as_ref().map_or_else(
                || (0, Vec::new()),
                |owner| {
                    (
                        owner.waiting(),
                        owner
                            .snapshot
                            .items
                            .iter()
                            .map(|item| item.message_id)
                            .collect(),
                    )
                },
            ))
        })
        .await
        .ok()?;
    let disk_path = runtime_store::discord_pending_queue_root().map(|root| {
        root.join(provider.as_str())
            .join(&shared.token_hash)
            .join(format!("{}.json", channel_id.get()))
    });
    let disk_present = disk_path.as_ref().and_then(|path| path.try_exists().ok());
    Some(PendingQueueSnapshot {
        queue_depth,
        disk_present,
        message_ids,
    })
}

pub async fn schedule_pending_queue_drain_after_cancel(
    registry: &HealthRegistry,
    provider_name: &str,
    channel_id: ChannelId,
    reason: &'static str,
) -> PostCancelDrainOutcome {
    let Some(provider) = ProviderKind::from_str(provider_name) else {
        return PostCancelDrainOutcome::skipped();
    };
    let Some(shared) = shared_for_provider(registry, &provider, channel_id).await else {
        return PostCancelDrainOutcome::skipped();
    };
    let Some(snapshot) =
        snapshot_pending_queue_state_for_shared(&shared, &provider, channel_id).await
    else {
        return PostCancelDrainOutcome::skipped();
    };
    let post_depth = if snapshot.disk_present != Some(false) {
        #[cfg(unix)]
        {
            match adopt_waiting_queue(&shared, &provider, channel_id).await {
                Ok((mailbox, true)) => match mailbox.try_snapshot().await {
                    Ok(snapshot) => snapshot.queue_depth(),
                    Err(_) => return PostCancelDrainOutcome::skipped(),
                },
                Ok((_, false)) => return PostCancelDrainOutcome::skipped(),
                Err(error) => {
                    tracing::warn!(channel_id = channel_id.get(), %error, "pending queue owner unavailable");
                    return PostCancelDrainOutcome::skipped();
                }
            }
        }
        #[cfg(not(unix))]
        return PostCancelDrainOutcome::skipped();
    } else {
        snapshot.queue_depth
    };
    if post_depth != 0 {
        schedule_deferred_idle_queue_kickoff(shared.clone(), provider, channel_id, reason);
    }
    PostCancelDrainOutcome {
        queue_depth_after: Some(post_depth),
    }
}
