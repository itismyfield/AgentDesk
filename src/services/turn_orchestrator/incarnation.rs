//! One registry entry is one mailbox actor incarnation. A purge
//! (`registry_purge.rs`) can replace it, so follow-up to an accepted request is
//! bound to the handle that sent it, never re-resolved by channel. The re-mint
//! fence is the exception: every incarnation shares it (`remint_fence.rs`).

use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId};

use super::pending_queue_persistence::{
    self, pending_queue_file_path, queued_recovery::v2_source_held,
};
use super::{
    ChannelMailboxHandle, ChannelMailboxRegistry, ChannelMailboxState, GLOBAL_CHANNEL_MAILBOXES,
    GLOBAL_RECOVERY_DONE_SIGNALS, RecoveryDoneSignal, claim_observation, queued_head, remint_fence,
    spawn_channel_mailbox,
};
use crate::services::provider::ProviderKind;

pub async fn queue_holds_source(
    provider: &ProviderKind,
    token_hash: &str,
    channel: ChannelId,
    message: MessageId,
) -> Result<bool, String> {
    let path = pending_queue_file_path(provider, token_hash, channel)
        .ok_or("pending queue root unavailable")?;
    let namespace = format!("{}/{token_hash}", provider.as_str());
    if let Some(mailbox) =
        ChannelMailboxRegistry::global_handle(channel).filter(|mailbox| !mailbox.is_closed())
    {
        let held = mailbox
            .v2_read(move |owner| {
                let Some(owner) = owner.filter(|owner| {
                    owner.path == path
                        && owner.snapshot.namespace.as_deref() == Some(namespace.as_str())
                }) else {
                    return Ok(None);
                };
                owner.require_confirmed_snapshot()?;
                Ok(Some(v2_source_held(&owner.snapshot)))
            })
            .await?;
        if let Some(held) = held {
            return Ok(held);
        }
    }
    let (provider, token_hash) = (provider.clone(), token_hash.to_owned());
    tokio::task::spawn_blocking(move || {
        pending_queue_persistence::queue_holds_source(&provider, &token_hash, channel, message)
    })
    .await
    .map_err(|error| error.to_string())?
}

impl ChannelMailboxState {
    /// The state a newly spawned actor starts from, sharing the channel's fence.
    pub(super) fn spawned(
        channel_id: ChannelId,
        fence: remint_fence::FenceCell,
        pending_clear: queued_head::ClearSlot,
    ) -> Self {
        Self {
            claim_log: claim_observation::ClaimLog::spawned(channel_id),
            remint_fence: fence,
            pending_clear,
            ..Default::default()
        }
    }
}

impl ChannelMailboxHandle {
    pub fn recovery_done(&self) -> &Arc<RecoveryDoneSignal> {
        &self.recovery_done
    }

    pub fn same_actor(&self, other: &Self) -> bool {
        self.sender.same_channel(&other.sender)
    }
}

impl ChannelMailboxRegistry {
    pub fn handle(&self, channel_id: ChannelId) -> ChannelMailboxHandle {
        if let Some(existing) = self.handles.get(&channel_id) {
            return existing.clone();
        }

        let resolved = match self.handles.entry(channel_id) {
            dashmap::mapref::entry::Entry::Occupied(entry) => entry.get().clone(),
            dashmap::mapref::entry::Entry::Vacant(entry) => {
                let signal = Arc::new(RecoveryDoneSignal::new());
                let handle = spawn_channel_mailbox(
                    channel_id,
                    self.fence_cell(channel_id),
                    self.clear_slot(channel_id),
                    signal.clone(),
                );
                // Publish the signal before the handle, so a purge that can see
                // the handle can also unlink its signal. Never displace another
                // actor's global mirror: a recovery kickoff publishes its own.
                self.recovery_done.insert(channel_id, signal.clone());
                GLOBAL_RECOVERY_DONE_SIGNALS
                    .entry(channel_id)
                    .or_insert(signal);
                entry.insert(handle.clone());
                handle
            }
        };
        GLOBAL_CHANNEL_MAILBOXES.insert(channel_id, resolved.clone());
        resolved
    }

    /// #2443 — the recovery-done signal of the channel's live actor
    /// incarnation, creating the actor if none is registered, mirrored into
    /// `GLOBAL_RECOVERY_DONE_SIGNALS` as a recovery kickoff would. Test-only:
    /// production follow-up marks [`ChannelMailboxHandle::recovery_done`] of
    /// the handle that sent the request, never the signal re-resolved by channel.
    #[cfg(any(test, feature = "test-support"))]
    pub fn recovery_done(&self, channel_id: ChannelId) -> Arc<RecoveryDoneSignal> {
        let signal = self.handle(channel_id).recovery_done.clone();
        GLOBAL_RECOVERY_DONE_SIGNALS.insert(channel_id, signal.clone());
        signal
    }
}
