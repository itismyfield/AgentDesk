//! One registry entry is one mailbox actor incarnation. A purge
//! (`registry_purge.rs`) can replace it, so follow-up to an accepted request is
//! bound to the handle that sent it, never re-resolved by channel. The re-mint
//! fence is the exception: every incarnation shares it (`remint_fence.rs`).

use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::{
    ChannelMailboxHandle, ChannelMailboxRegistry, ChannelMailboxState, RecoveryDoneSignal,
    claim_observation, remint_fence, spawn_channel_mailbox,
};

impl ChannelMailboxState {
    /// The state a newly spawned actor starts from, sharing the channel's fence.
    pub(super) fn spawned(channel_id: ChannelId, fence: remint_fence::FenceCell) -> Self {
        Self {
            claim_log: claim_observation::ClaimLog::spawned(channel_id),
            remint_fence: fence,
            ..Default::default()
        }
    }
}

impl ChannelMailboxHandle {
    pub fn recovery_done(&self) -> &Arc<RecoveryDoneSignal> {
        &self.recovery_done
    }

    pub(super) fn register(&self, channel: ChannelId) {
        let registration = super::MailboxRegistration {
            sender: self.sender.downgrade(),
            recovery_done: Arc::downgrade(&self.recovery_done),
        };
        super::MAILBOXES.insert(channel, registration);
    }

    pub(super) fn unregister(&self, channel: ChannelId) {
        let signal = Arc::downgrade(&self.recovery_done);
        super::MAILBOXES.remove_if(&channel, |_, entry| entry.recovery_done.ptr_eq(&signal));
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

        self.handles
            .entry(channel_id)
            .or_insert_with(|| {
                let signal = Arc::new(RecoveryDoneSignal::new());
                let handle = spawn_channel_mailbox(channel_id, self.fence_cell(channel_id), signal);
                handle.register(channel_id);
                handle
            })
            .clone()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn recovery_done(&self, channel_id: ChannelId) -> Arc<RecoveryDoneSignal> {
        self.handle(channel_id).recovery_done
    }
}
