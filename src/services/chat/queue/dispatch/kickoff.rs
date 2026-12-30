use super::super::*;
#[cfg(any(test, feature = "test-support"))]
#[path = "owner_race_hook_test_support.rs"]
mod owner_race_hook_test_support;
#[cfg(any(test, feature = "test-support"))]
pub use owner_race_hook_test_support::{install_owner_race_pause, owner_race_pause};

#[cfg(unix)]
async fn owned(
    shared: &SharedData,
    channel: ChannelId,
) -> Option<(
    crate::services::turn_orchestrator::ChannelMailboxHandle,
    bool,
)> {
    let mailbox = shared.mailbox_peek(channel)?;
    match mailbox
        .v2_request(|slot| Ok(slot.as_ref().map(|owner| owner.front().is_some())))
        .await
    {
        Ok(owned) => owned.map(|waiting| (mailbox, waiting)),
        Err(error) => {
            tracing::warn!(%channel, %error, "queue owner unavailable");
            None
        }
    }
}

pub(in crate::services::chat) async fn wake_owner(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) {
    #[cfg(unix)]
    {
        if provider != &shared.provider || shared.channel_restart_recovery_pending(channel) {
            return;
        }
        let release = queue::QueueReleaseWatch::observe(shared, provider, channel);
        if crate::config::remote_agents::blocks_local(
            channel.get(),
            session_runtime::known_thread_parent(channel),
        ) {
            release.arm("queued_route_policy_released");
            return;
        }
        if shared.restart.input_grants.stopped() {
            return;
        }
        let installed = owned(shared, channel).await;
        #[cfg(any(test, feature = "test-support"))]
        queue::backstop::hook_tests::owner_answered_for_tests(channel, installed.is_some()).await;
        let Some((mailbox, waiting)) = installed else {
            return;
        };
        if queue_dispatch::canary_workspace::parked(shared, provider, channel).await {
            return;
        }
        #[cfg(any(test, feature = "test-support"))]
        owner_race_pause(channel, "owner_wake_before_dispatch").await;
        if waiting
            && !shared.reset_pending(channel).await.unwrap_or(true)
            && mailbox.cancel_active_background_turn_if_current().await
        {
            return;
        }
        if shared
            .mailbox_peek(channel)
            .is_some_and(|current| current.same_actor(&mailbox))
        {
            shared.owner_wake(channel);
        }
    }
    #[cfg(not(unix))]
    let _ = (shared, provider, channel);
}

pub async fn kickoff_idle_queues(shared: &Arc<SharedData>, provider: &ProviderKind) {
    kickoff_queues(shared, provider, false).await;
}

pub(in crate::services::chat) async fn kickoff_waiting_queues(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    kickoff_queues(shared, provider, true).await;
}

async fn kickoff_queues(shared: &Arc<SharedData>, provider: &ProviderKind, waiting_only: bool) {
    for (channel, snapshot) in shared.mailboxes.snapshot_all().await {
        if (snapshot.cancel_token.is_none() || snapshot.active_turn_kind.is_background())
            && snapshot.recovery_started_at.is_none()
            && snapshot
                .v2_queue
                .is_some_and(|(depth, held)| held && (!waiting_only || depth > 0))
        {
            wake_owner(shared, provider, channel).await;
        }
    }
}

pub async fn queued_owner_name(shared: &SharedData, author: UserId) -> String {
    match author.get() {
        0 | 1 => "system".to_string(),
        id => (shared.runtime_ports.user_name)(&shared.http, author)
            .await
            .unwrap_or_else(|| format!("user-{id}")),
    }
}
