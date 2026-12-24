//! The actor's half of settling a boot restore whose merge failed: it runs its own reservation and
//! marker upkeep, then reports whether the queue and a trusted marker could be read.

use poise::serenity_prelude::ChannelId;
use tokio::sync::oneshot;

use super::super::pending_queue_persistence::load_channel_pending_dispatch_marker_checked;
use super::super::{
    ChannelMailboxHandle, ChannelMailboxMsg, ChannelMailboxState, MailboxUnreachable,
    QueuePersistenceContext,
};
use super::{
    clear_stale_pending_dispatch_reservation, hydrate_pending_queue_from_disk_if_present,
    marker_trusted,
};

pub(crate) struct HeldSettleMsg {
    persistence: QueuePersistenceContext,
    reply: oneshot::Sender<Result<(), String>>,
}

impl HeldSettleMsg {
    pub(in crate::services::turn_orchestrator) fn refuse(self, error: String) {
        let _ = self.reply.send(Err(error));
    }

    pub(in crate::services::turn_orchestrator) fn step(
        self,
        state: &mut ChannelMailboxState,
        channel_id: ChannelId,
    ) {
        let _ = self.reply.send(probe(state, channel_id, &self.persistence));
    }
}

/// Clears an orphaned reservation and restores the disk queue and a trusted marker the way a take
/// would, but regardless of whether anything could be dispatched now.
fn probe(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> Result<(), String> {
    let _ = clear_stale_pending_dispatch_reservation(state, channel_id);
    let hydrated = hydrate_pending_queue_from_disk_if_present(state, channel_id, persistence);
    if let Some(error) = hydrated.persistence_error {
        return Err(error);
    }
    // A marker a clear could not remove was discarded by that clear; it decides nothing.
    if marker_trusted(state, persistence) {
        let (provider, token_hash) = (&persistence.provider, persistence.token_hash.as_str());
        load_channel_pending_dispatch_marker_checked(provider, token_hash, channel_id)?;
    }
    Ok(())
}

impl ChannelMailboxHandle {
    /// The actor's reservation and marker upkeep, and whether a held boot restore may settle.
    pub async fn held_settle_probe(
        &self,
        persistence: QueuePersistenceContext,
    ) -> Result<Result<(), String>, MailboxUnreachable> {
        self.request(|reply| {
            let msg = HeldSettleMsg { persistence, reply };
            ChannelMailboxMsg::Injection(super::super::injected_inputs::InjectionMsg::Held(msg))
        })
        .await
    }
}
