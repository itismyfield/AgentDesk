use poise::serenity_prelude as serenity;
use serenity::ChannelId;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::SharedData;
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;

pub struct RunningTurns {
    pub channels: HashSet<ChannelId>,
    unread: HashSet<ChannelId>,
    scanned: bool,
}

impl RunningTurns {
    fn read(scanned: bool) -> Self {
        Self {
            channels: HashSet::new(),
            unread: HashSet::new(),
            scanned,
        }
    }

    pub fn complete(&self) -> bool {
        self.scanned && self.unread.is_empty()
    }

    pub fn holds(&self, channel: ChannelId) -> Option<bool> {
        if self.channels.contains(&channel) {
            return Some(true);
        }
        (self.scanned && !self.unread.contains(&channel)).then_some(false)
    }

    #[cfg(unix)]
    fn stored(owners: &super::native_owners::ChannelOwners<SharedData>) -> Self {
        let mut turns = Self::read(true);
        let channels = owners.delivery_channels().into_iter();
        for channel in channels.filter_map(std::num::NonZeroU64::new) {
            match owners.has_active_turn(channel.get()) {
                Ok(true) => {
                    turns.channels.insert(channel.into());
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(
                        channel_id = channel.get(),
                        ?error,
                        "stored settlement unreadable"
                    );
                    turns.unread.insert(channel.into());
                }
            }
        }
        turns
    }

    pub fn with_mailboxes(
        mut self,
        mailboxes: &HashMap<ChannelId, ChannelMailboxSnapshot>,
    ) -> Self {
        self.channels.extend(
            mailboxes
                .iter()
                .filter(|(_, snapshot)| snapshot.cancel_token.is_some())
                .map(|(channel, _)| *channel),
        );
        self
    }
}

#[cfg(unix)]
async fn read_settlement<T: Send + 'static>(
    shared: &Arc<SharedData>,
    unowned: T,
    unread: T,
    read: impl FnOnce(&super::native_owners::ChannelOwners<SharedData>) -> T + Send + 'static,
) -> T {
    let shared = Arc::clone(shared);
    tokio::task::spawn_blocking(move || {
        shared
            .restart
            .native_channel_owners
            .get()
            .map_or(unowned, read)
    })
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(%error, "stored settlement scan unavailable");
        unread
    })
}

pub async fn settled_turn_channels(shared: &Arc<SharedData>) -> RunningTurns {
    #[cfg(unix)]
    return read_settlement(
        shared,
        RunningTurns::read(true),
        RunningTurns::read(false),
        RunningTurns::stored,
    )
    .await;
    #[cfg(not(unix))]
    {
        let _ = shared;
        RunningTurns::read(true)
    }
}

pub async fn settled_turn_channels_by(
    shared: &Arc<SharedData>,
    deadline: tokio::time::Instant,
) -> RunningTurns {
    tokio::time::timeout_at(deadline, settled_turn_channels(shared))
        .await
        .unwrap_or_else(|_| RunningTurns::read(false))
}

async fn settlement_holds_turn(shared: &Arc<SharedData>, channel: ChannelId) -> Option<bool> {
    #[cfg(unix)]
    return read_settlement(shared, Some(false), None, move |owners| {
        owners
            .has_active_turn(channel.get())
            .inspect_err(|error| {
                tracing::warn!(
                    channel_id = channel.get(),
                    ?error,
                    "stored settlement unreadable"
                );
            })
            .ok()
    })
    .await;
    #[cfg(not(unix))]
    {
        let _ = (shared, channel);
        Some(false)
    }
}

pub async fn settlement_holds_turn_or_unreadable(
    shared: &Arc<SharedData>,
    channel: ChannelId,
) -> bool {
    settlement_holds_turn(shared, channel).await.unwrap_or(true)
}

pub async fn observed_channel_turn(shared: &Arc<SharedData>, channel: ChannelId) -> Option<bool> {
    if mailbox_has_active_turn(shared, channel).await {
        return Some(true);
    }
    settlement_holds_turn(shared, channel).await
}

pub async fn channel_runs_turn(shared: &Arc<SharedData>, channel: ChannelId) -> bool {
    observed_channel_turn(shared, channel).await.unwrap_or(true)
}

// Every probe here looks up without creating: a purged channel stays purged, and
// an absent mailbox holds no turn, as a freshly spawned actor would report.

/// Unreachable reads as idle: a dead actor admits no turn either way, the one
/// reclaim caller (session idle cleanup) has independent liveness guards, and
/// "busy" would permanently hold a live parent channel or voice path.
pub async fn mailbox_has_active_turn(shared: &SharedData, channel_id: ChannelId) -> bool {
    let Some(mailbox) = shared.mailbox_peek(channel_id) else {
        return false;
    };
    mailbox.has_active_turn().await.unwrap_or(false)
}

/// #3167 — true only when a *real* (non-background) active turn holds the
/// slot. The external-input dequeue uses this instead of
/// `mailbox_has_active_turn` so a continuously-cycling background turn
/// (monitor relay / self-paced TUI loop) does not starve a queued user
/// intervention. Unreachable reads as idle, as in `mailbox_has_active_turn`.
pub async fn mailbox_has_blocking_active_turn(shared: &SharedData, channel_id: ChannelId) -> bool {
    let Some(mailbox) = shared.mailbox_peek(channel_id) else {
        return false;
    };
    mailbox.has_blocking_active_turn().await.unwrap_or(false)
}

/// Unreachable reads as busy: for callers that must not act on a channel
/// whose turn they cannot rule out. Unix-only: its sole caller is the tmux module.
#[cfg(unix)]
pub async fn mailbox_has_active_turn_or_unreachable(
    shared: &SharedData,
    channel_id: ChannelId,
) -> bool {
    let Some(mailbox) = shared.mailbox_peek(channel_id) else {
        return false;
    };
    mailbox.has_active_turn().await.unwrap_or(true)
}

/// Blocking-turn counterpart of `mailbox_has_active_turn_or_unreachable`.
pub async fn mailbox_has_blocking_active_turn_or_unreachable(
    shared: &SharedData,
    channel_id: ChannelId,
) -> bool {
    let Some(mailbox) = shared.mailbox_peek(channel_id) else {
        return false;
    };
    mailbox.has_blocking_active_turn().await.unwrap_or(true)
}

/// Waits for the channel's turn to end; an unreachable actor never counts as ended.
pub async fn wait_for_turn_end(
    shared: &SharedData,
    channel_id: ChannelId,
    timeout: std::time::Duration,
) -> bool {
    let start = tokio::time::Instant::now();
    while let Some(mailbox) = shared.mailbox_peek(channel_id)
        && mailbox.has_active_turn().await != Ok(false)
    {
        if start.elapsed() >= timeout {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    true
}

#[cfg(test)]
mod mailbox_unreachable_tests {
    #[cfg(unix)]
    use super::mailbox_has_active_turn_or_unreachable;
    use super::{
        mailbox_has_active_turn, mailbox_has_blocking_active_turn,
        mailbox_has_blocking_active_turn_or_unreachable, wait_for_turn_end,
    };
    use crate::services::discord::make_shared_data_for_tests;
    use poise::serenity_prelude::ChannelId;

    #[tokio::test]
    async fn unreachable_actor_is_idle_to_wrapper_but_never_ends_the_turn_wait() {
        let shared = make_shared_data_for_tests();
        let channel_id = ChannelId::new(6_046_001);
        shared.mailboxes.insert_unreachable_for_test(channel_id);

        assert!(!mailbox_has_active_turn(&shared, channel_id).await);
        assert!(!mailbox_has_blocking_active_turn(&shared, channel_id).await);
        assert!(!wait_for_turn_end(&shared, channel_id, std::time::Duration::ZERO).await);
        #[cfg(unix)]
        assert!(mailbox_has_active_turn_or_unreachable(&shared, channel_id).await);
        assert!(mailbox_has_blocking_active_turn_or_unreachable(&shared, channel_id).await);
    }
}
