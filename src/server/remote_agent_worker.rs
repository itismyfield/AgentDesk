use std::sync::Arc;
use std::time::{Duration, Instant};

use sqlx::PgPool;

use crate::config::remote_agents;
use crate::server::routes::remote_agent_mcp::{authorized_subscription, events};
use adk_runtime::services::remote_agent_mailbox::{
    self as mailbox, WakeLease, WakeResult, subscriptions,
};

pub(super) async fn run(pool: Arc<PgPool>) {
    let mut interval = tokio::time::interval(Duration::from_secs(3));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut prune_at = Instant::now();
    loop {
        interval.tick().await;
        if let Err(error) = mailbox::expire_due(&pool, 16).await {
            tracing::warn!(%error, "remote mailbox expiry unavailable");
        }
        if Instant::now() >= prune_at {
            if let Err(error) = mailbox::prune_content(&pool, 128).await {
                tracing::warn!(%error, "remote mailbox retention unavailable");
            }
            prune_at = Instant::now() + Duration::from_secs(60);
        }
        let leases = match mailbox::claim_wake(&pool, 4).await {
            Ok(leases) => leases,
            Err(error) => {
                tracing::warn!(%error, "remote mailbox wake claim unavailable");
                continue;
            }
        };
        futures::future::join_all(leases.iter().map(|lease| {
            let pool = pool.as_ref();
            async move {
                let result = send(lease).await;
                if let Err(error) = mailbox::finish_wake(pool, lease, result).await {
                    tracing::warn!(%error, "remote mailbox wake acknowledgement unavailable");
                }
            }
        }))
        .await;
    }
}

async fn send(lease: &WakeLease) -> WakeResult {
    let Some(config) = remote_agents::current() else {
        return WakeResult::Stop;
    };
    let peer = config.peers.iter().find(|(name, peer)| {
        peer.mailbox_id == lease.mailbox_id
            && config.peer_identity(name, peer).as_deref() == Some(lease.peer_identity.as_str())
    });
    let Some((_, peer)) = peer else {
        return WakeResult::Stop;
    };
    if remote_agents::local_node() != Some(peer.home_node.as_str()) {
        return WakeResult::Retry;
    }
    let subscription = subscriptions::load(&lease.peer_identity, &peer.home_node);
    let Ok(Some(subscription)) = subscription else {
        return WakeResult::Retry;
    };
    let Ok(remaining) = (lease.deadline_at - chrono::Utc::now()).to_std() else {
        return WakeResult::Stop;
    };
    tokio::time::timeout(remaining, async {
        match authorized_subscription(config, &subscription).await {
            Ok(false) | Err(()) => return WakeResult::Retry,
            Ok(true) => {}
        }
        let Ok(Some(current)) = subscriptions::load(&lease.peer_identity, &peer.home_node) else {
            return WakeResult::Retry;
        };
        if current.id != subscription.id || current.token != subscription.token {
            return WakeResult::Retry;
        }
        events::wake(lease, &current, &peer.callback_host).await
    })
    .await
    .unwrap_or(WakeResult::Stop)
}
