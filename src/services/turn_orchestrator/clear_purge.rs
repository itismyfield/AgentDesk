use super::clear_channel::ActivePolicy;
use super::*;

impl ChannelMailboxState {
    fn discard_dispatch(&mut self) {
        clear_pending_user_dispatch(self);
        self.recently_valve_cleared_dispatch = None;
    }

    pub(super) fn begin_queue_clear(&mut self, persistence: &QueuePersistenceContext) {
        self.discard_dispatch();
        queued_head::release_for_clear(self, persistence);
        self.remint_fence.begin_clear();
    }
}

pub(super) fn clear_and_signal(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: QueuePersistenceContext,
    active: ActivePolicy,
) -> ClearChannelResult {
    let result = clear_channel::clear_channel_state(state, channel_id, persistence, active);
    if active == ActivePolicy::Release
        && !result.persistence.failed.contains(&"queue_read_only")
        && !result.persistence.failed.contains(&"native_input")
    {
        super::mark_turn_finished_signal_done(channel_id);
    }
    result
}

pub(super) fn purge_queue(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: QueuePersistenceContext,
    clear_cancelled_active_anchor: bool,
    reply: oneshot::Sender<PurgeQueueResult>,
) {
    let cleared_active_anchor = clear_cancelled_active_anchor && state.active_cancelled();
    let allowed = queued_head::refuse_destructive(state, channel_id, &persistence).and_then(|()| {
        if cleared_active_anchor {
            policy_close::permit_ordinary_release(state)
        } else {
            Ok(())
        }
    });
    if let Err(error) = allowed {
        tracing::warn!(%channel_id, %error, "mailbox purge refused");
        let _ = reply.send(PurgeQueueResult {
            queued_head_refused: true,
            own_files_removed: Some(0),
            queue_len_after: state.intervention_queue.len(),
            ..Default::default()
        });
        return;
    }
    if cleared_active_anchor {
        release_active_turn_anchor(state, channel_id, Some(&persistence.provider));
    }
    state.last_persistence = Some(persistence.clone());
    let disk_files_removed =
        remove_channel_pending_queue_files_all_tokens(&persistence.provider, channel_id);
    let own_files_present =
        channel_queue_files_present(&persistence.provider, &persistence.token_hash, channel_id);
    let previous_queue = state.intervention_queue.clone();
    let keep = queued_head::protected_len(state, channel_id, &persistence);
    let drained = state.intervention_queue.drain(keep..).count();
    let purge_persisted = persist_queue_or_restore(
        state,
        channel_id,
        &persistence,
        previous_queue,
        "purge_queue",
    )
    .is_ok();
    let drained = if purge_persisted { drained } else { 0 };
    if purge_persisted {
        state.discard_dispatch();
        delete_pending_dispatch_marker_with_persistence(&persistence, channel_id, "purge_queue");
    }
    if cleared_active_anchor {
        mark_turn_finished_signal_done(channel_id);
    }
    let _ = reply.send(PurgeQueueResult {
        drained,
        disk_files_removed,
        cleared_active_anchor,
        own_files_removed: if purge_persisted {
            own_files_present
        } else {
            Some(0)
        },
        queue_len_after: state.intervention_queue.len(),
        queued_head_refused: false,
    });
}
