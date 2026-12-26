use std::future::Future;
use std::sync::Arc;

use dashmap::mapref::entry::Entry;
use poise::serenity_prelude::ChannelId;
use tokio::sync::OwnedRwLockWriteGuard;

pub use super::closed_verdict::MailboxRefusal;
use super::{
    ChannelMailboxHandle, ChannelMailboxMsg, ChannelMailboxRegistry, ChannelMailboxState,
    GLOBAL_TURN_FINISHED_SIGNALS, RecoveryKickoffResult, TryStartTurnResult, TurnFinishedSignal,
};

fn close_if_idle_verdict(state: &ChannelMailboxState) -> Result<(), &'static str> {
    if state.cancel_token.is_some() {
        return Err("live_cancel_token");
    }
    if state.v2_queue().is_some_and(|(_, held)| held)
        || state
            .queued_head
            .v2
            .as_ref()
            .is_some_and(|owner| owner.pending.is_some())
    {
        return Err("queue_not_empty");
    }
    if state.recovery_started_at.is_some() {
        return Err("recovery_in_progress");
    }
    Ok(())
}

mod idle_verdict;
pub(super) use idle_verdict::answer_close_if_idle;

pub(super) fn gate_closed_arm(
    state: &ChannelMailboxState,
    channel_id: ChannelId,
    msg: ChannelMailboxMsg,
) -> Option<ChannelMailboxMsg> {
    use ChannelMailboxMsg as M;
    if !state.closed {
        return Some(msg);
    }
    let arm = match msg {
        M::Snapshot { .. }
        | M::HasActiveTurn { .. }
        | M::HasBlockingActiveTurn { .. }
        | M::CancelToken { .. }
        | M::CloseIfIdle { .. } => return Some(msg),
        #[cfg(any(test, feature = "test-support"))]
        M::AgeActiveTurnForTest { .. } => return Some(msg),
        M::TryStartTurn { reply, .. } => {
            let _ = reply.send(TryStartTurnResult::default());
            "TryStartTurn"
        }
        M::RecoveryKickoff { reply, .. } => {
            let _ = reply.send(RecoveryKickoffResult::RefusedClosed);
            "RecoveryKickoff"
        }
        M::Injection(injection) => injection.refuse("actor_closed".to_string()),
        // Reply dropped: the handle's offline fallback is the refusal, and what an idle closed
        // actor would answer anyway; finish wrappers read `mailbox_online: false` and stop.
        M::CancelActiveTurn { .. } | M::CancelActiveTurnIfCurrentUnlessHerdr { .. } => {
            "CancelActiveTurn"
        }
        M::CancelActiveBackgroundTurnIfCurrent { .. } => "CancelActiveBackgroundTurnIfCurrent",
        M::HasPendingSoftQueue { .. } => "HasPendingSoftQueue",
        M::FinishTurn { .. } => "FinishTurn",
        M::FinishTurnIfMatches { .. } => "FinishTurnIfMatches",
        M::FinishTurnIfToken { .. } => "FinishTurnIfToken",
        #[cfg(any(test, feature = "test-support"))]
        M::TurnFixture(_) => "TurnFixture",
        #[cfg(any(test, feature = "test-support"))]
        M::HardStop { .. } => "HardStop",
        M::FinishCancelledTurn { .. } => "FinishCancelledTurn",
        M::RestartDrain { .. } => "RestartDrain",
        M::PurgeQueue { .. } => "PurgeQueue",
        #[cfg(unix)]
        M::PurgeQueueIfUnchanged(request) => request.refuse_closed(),
        M::CancelQueuedPrimaryMessage { .. } => "CancelQueuedPrimaryMessage",
        // Verdict arms: their empty answer would read as "nothing to do".
        M::ClearRecoveryMarker { reply } => reply.refuse("ClearRecoveryMarker"),
        M::Clear { reply, .. } => reply.refuse("Clear"),
    };
    tracing::warn!(
        channel = channel_id.get(),
        arm,
        "purge-closed mailbox refused a request"
    );
    None
}

/// #3029(D): outcome of a `PurgeQueue` request.
#[derive(Debug, Default, Clone, Eq, PartialEq)]
pub struct PurgeQueueResult {
    /// The protected queued head refused the purge; queue and files are left untouched.
    pub queued_head_refused: bool,
    /// Number of intervention-queue entries drained.
    pub drained: usize,
    /// Number of persisted pending-queue/dispatch files removed across token
    /// namespaces for this channel.
    pub(crate) disk_files_removed: usize,
    /// Whether the request also released a *cancelled* active-turn anchor
    /// (only possible when `clear_cancelled_active_anchor` was requested and
    /// the anchored token was already cancelled).
    pub(crate) cleared_active_anchor: bool,
    /// Own queue/marker entries the empty save and marker delete could unlink; `None` = unknown.
    #[allow(dead_code)]
    pub(crate) own_files_removed: Option<usize>,
    /// In-memory queue length when the purge replied, after any rollback.
    #[allow(dead_code)]
    pub queue_len_after: usize,
}

/// Outcome of [`ChannelMailboxRegistry::remove_idle_entry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailboxPurgeOutcome {
    /// No registry entry existed for the channel — nothing to unlink.
    NoEntry,
    Removed,
    /// Live-work evidence appeared on the actor's `CloseIfIdle` verdict —
    /// refused, and the actor is left un-tombstoned.
    RefusedLiveWork(&'static str),
}

impl ChannelMailboxRegistry {
    /// Non-creating lookup: returns the existing handle for `channel_id`, or
    /// `None`. Unlike [`ChannelMailboxRegistry::handle`] this NEVER spawns a
    /// mailbox actor or inserts registry/global entries — safe for probes.
    pub fn peek(&self, channel_id: ChannelId) -> Option<ChannelMailboxHandle> {
        self.handles
            .get(&channel_id)
            .map(|entry| entry.value().clone())
    }

    pub async fn remove_idle_entry(&self, channel_id: ChannelId) -> MailboxPurgeOutcome {
        let Some(handle) = self.peek(channel_id) else {
            return MailboxPurgeOutcome::NoEntry;
        };
        self.remove_idle_handle(channel_id, &handle).await
    }

    pub async fn with_current_mailbox<Fut: Future>(
        &self,
        channel_id: ChannelId,
        request: impl FnOnce(ChannelMailboxHandle) -> Fut,
    ) -> Fut::Output {
        let fence = self.fence_cell(channel_id);
        let _admitted = fence.purge.read().await;
        request(self.handle(channel_id)).await
    }

    async fn remove_idle_handle(
        &self,
        channel_id: ChannelId,
        handle: &ChannelMailboxHandle,
    ) -> MailboxPurgeOutcome {
        let exclusion = self.fence_cell(channel_id).purge.write_owned().await;
        let turn_finished = GLOBAL_TURN_FINISHED_SIGNALS
            .get(&channel_id)
            .map(|signal| signal.clone());
        let result = handle
            .request(|reply| ChannelMailboxMsg::CloseIfIdle {
                purge: Box::new(IdlePurge {
                    registry: self.clone(),
                    handle: handle.clone(),
                    turn_finished: turn_finished.clone(),
                    _exclusion: exclusion,
                }),
                reply,
            })
            .await;
        match result {
            Ok(outcome) => outcome,
            Err(_) => self.unlink_idle_handle(channel_id, handle, turn_finished.as_ref(), None),
        }
    }

    fn unlink_idle_handle(
        &self,
        channel_id: ChannelId,
        handle: &ChannelMailboxHandle,
        turn_finished: Option<&Arc<TurnFinishedSignal>>,
        mut state: Option<&mut ChannelMailboxState>,
    ) -> MailboxPurgeOutcome {
        let Entry::Occupied(entry) = self.handles.entry(channel_id) else {
            return MailboxPurgeOutcome::RefusedLiveWork("actor_changed");
        };
        if !entry.get().same_actor(handle) {
            return MailboxPurgeOutcome::RefusedLiveWork("actor_changed");
        }
        if let Some(state) = state.as_deref_mut()
            && let Err(refusal) = close_if_idle_verdict(state)
        {
            return MailboxPurgeOutcome::RefusedLiveWork(refusal);
        }
        super::claim_observation::note_purge(channel_id);
        if let Some(signal) = turn_finished {
            GLOBAL_TURN_FINISHED_SIGNALS
                .remove_if(&channel_id, |_, mirrored| Arc::ptr_eq(mirrored, signal));
        }
        if let Some(state) = state {
            state.closed = true;
            handle.recovery_done().retirement.retire();
        }
        handle.unregister(channel_id);
        entry.remove();
        tracing::warn!(
            channel = channel_id.get(),
            "idle mailbox registry entry purged (in-memory unlink only)"
        );
        MailboxPurgeOutcome::Removed
    }
}

pub(super) struct IdlePurge {
    registry: ChannelMailboxRegistry,
    handle: ChannelMailboxHandle,
    turn_finished: Option<Arc<TurnFinishedSignal>>,
    _exclusion: OwnedRwLockWriteGuard<()>,
}

#[cfg(test)]
mod closed_gate_tests;

#[cfg(test)]
mod current_entry_tests;

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    use super::super::test_support::{AGENTDESK_ROOT_DIR_ENV, lock_test_env};
    use super::super::{
        ChannelMailboxRegistry, Intervention, InterventionMode, QueuePersistenceContext,
    };
    use super::MailboxPurgeOutcome;
    use crate::services::provider::{CancelToken, ProviderKind};

    // The GLOBAL_* maps are process-wide; every test here uses a unique
    // channel id (93293xxx block) so parallel tests cannot collide.

    struct EnvGuard;

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
        }
    }

    pub(super) fn make_intervention(message_id: u64, text: &str) -> Intervention {
        Intervention {
            author_id: UserId::new(7),
            author_is_bot: false,
            message_id: MessageId::new(message_id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(message_id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: text.to_string(),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    fn test_persistence(token_hash: &str) -> QueuePersistenceContext {
        QueuePersistenceContext::new(&ProviderKind::Claude, token_hash, None)
    }

    /// #3297 round-2 red-green (codex TOCTOU finding): a `TryStartTurn`
    /// processed by the actor AFTER the purge's idle verdict — i.e. the
    /// interleaving where, pre-fix, the start landed between the idle
    /// `snapshot()` and the registry unlink — must be REFUSED. To the actor,
    /// "between verdict and unlink" and "after unlink" are indistinguishable
    /// (the unlink never touches the actor), so driving the start through a
    /// retained handle clone after `remove_idle_entry` pins exactly the
    /// post-snapshot interleaving deterministically. Pre-fix this test fails:
    /// the start returned `true`, activating a turn on an actor that the
    /// purge had just severed from the registry/global mirrors.
    #[tokio::test]
    async fn purged_actor_refuses_a_racing_try_start_turn() {
        let registry = ChannelMailboxRegistry::default();
        let channel = ChannelId::new(93_293_006);
        // The racing starter's retained handle clone (in production: a task
        // that resolved the handle before the purge, or a start already
        // queued in the actor mailbox behind the idle verdict).
        let stale_handle = registry.handle(channel);

        assert_eq!(
            registry.remove_idle_entry(channel).await,
            MailboxPurgeOutcome::Removed
        );

        let started = stale_handle
            .try_start_turn(
                Arc::new(CancelToken::new()),
                UserId::new(7),
                MessageId::new(11),
            )
            .await;
        assert!(
            !started,
            "a start racing the purge must be refused by the closed tombstone \
             (pre-fix it activated a turn on the unlinked actor)"
        );
        assert!(
            !stale_handle.has_active_turn().await.unwrap(),
            "the tombstoned actor must remain idle"
        );

        // The channel itself stays serviceable: a fresh registry resolution
        // mints a NEW actor that accepts work normally.
        let fresh_handle = registry.handle(channel);
        assert!(
            fresh_handle
                .try_start_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(7),
                    MessageId::new(12),
                )
                .await,
            "a freshly minted actor must accept work after the purge"
        );
        let _ = fresh_handle.hard_stop().await;
    }

    #[test]
    fn enqueue_during_purge_lands_on_the_successor() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let registry = ChannelMailboxRegistry::default();
            let channel = ChannelId::new(93_293_103);
            let stale_handle = registry.handle(channel);
            let mut purge = std::pin::pin!(registry.remove_idle_entry(channel));
            assert!(futures::poll!(purge.as_mut()).is_pending());
            assert!(!stale_handle.has_active_turn().await.unwrap());

            let fresh_handle = registry.handle(channel);
            let persistence = test_persistence("registry-purge-r3");
            let (path, namespace) =
                super::super::queued_head::v2_queue(&persistence, channel).unwrap();
            fresh_handle.v2_adopt(path, namespace).await.unwrap();
            let original =
                super::super::pending_queue_persistence::pending_queue_item_from_intervention(
                    &make_intervention(12, "arrived during purge"),
                    channel,
                    None,
                    std::time::SystemTime::now(),
                    Instant::now(),
                );
            fresh_handle
                .v2_admit_ticket(original, "purge-race".into())
                .await
                .unwrap();
            assert!(!fresh_handle.same_actor(&stale_handle));
            assert_eq!(
                fresh_handle
                    .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.len()))
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(purge.await, MailboxPurgeOutcome::Removed);
            assert!(
                stale_handle
                    .v2_request(|slot| Ok(slot.is_none()))
                    .await
                    .is_err()
            );

            let _ = fresh_handle.purge_queue(persistence, false).await;
        });
    }
}
