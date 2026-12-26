use super::super::*;
#[cfg(any(test, feature = "test-support"))]
#[path = "owner_race_hook_test_support.rs"]
mod owner_race_hook_test_support;
#[cfg(any(test, feature = "test-support"))]
pub use owner_race_hook_test_support::{install_owner_race_pause, owner_race_pause};

#[cfg(unix)]
async fn owned(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<(
    crate::services::turn_orchestrator::ChannelMailboxHandle,
    bool,
)> {
    let mailbox = shared.mailbox_peek(channel)?;
    let persistence = shared.queue_persistence_context(provider);
    let Ok((path, namespace)) = crate::services::turn_orchestrator::v2_queue(&persistence, channel)
    else {
        return None;
    };
    match mailbox
        .v2_request(move |slot| {
            Ok(slot
                .as_ref()
                .filter(|owner| {
                    owner.path == path
                        && owner.snapshot.namespace.as_deref() == Some(namespace.as_str())
                })
                .map(|owner| owner.front().is_some()))
        })
        .await
    {
        Ok(owned) => owned.map(|waiting| (mailbox, waiting)),
        Err(error) => {
            tracing::warn!(%channel, %error, "queue owner unavailable");
            None
        }
    }
}

pub(in crate::services::discord) async fn wake_owner(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) {
    #[cfg(unix)]
    {
        if provider != &shared.provider || shared.channel_restart_recovery_pending(channel) {
            return;
        }
        let release = queue_io::QueueReleaseWatch::observe(shared, provider, channel);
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
        let installed = owned(shared, provider, channel).await;
        #[cfg(any(test, feature = "test-support"))]
        queue_io::backstop::hook_tests::owner_answered_for_tests(channel, installed.is_some())
            .await;
        let Some((mailbox, waiting)) = installed else {
            return;
        };
        if queue_dispatch::canary_workspace::parked(shared, provider, channel).await {
            return;
        }
        #[cfg(any(test, feature = "test-support"))]
        owner_race_pause(channel, "owner_wake_before_dispatch").await;
        if waiting && mailbox.cancel_active_background_turn_if_current().await {
            return;
        }
        if shared
            .mailbox_peek(channel)
            .is_some_and(|current| current.same_actor(&mailbox))
        {
            (shared.router_ports.owner_wake)(shared, channel);
        }
    }
    #[cfg(not(unix))]
    let _ = (shared, provider, channel);
}

pub async fn kickoff_idle_queues(shared: &Arc<SharedData>, provider: &ProviderKind) {
    for (channel, snapshot) in shared.mailboxes.snapshot_all().await {
        if (snapshot.cancel_token.is_none() || snapshot.active_turn_kind.is_background())
            && snapshot.recovery_started_at.is_none()
            && snapshot.v2_queue.is_some_and(|(_, held)| held)
        {
            wake_owner(shared, provider, channel).await;
        }
    }
}

pub async fn queued_owner_name(http: &serenity::Http, author: UserId) -> String {
    match author.get() {
        0 | 1 => "system".to_string(),
        id => adk_runtime::services::discord_http::admitted(author.to_user(http))
            .await
            .map_or_else(|_| format!("user-{id}"), |u| u.name),
    }
}
