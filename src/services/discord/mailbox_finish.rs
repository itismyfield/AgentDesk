use poise::serenity_prelude as serenity;
use serenity::ChannelId;

use std::sync::Arc;

use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::registry_purge::MailboxRefusal;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ClearChannelResult, FinishTurnResult, HydratePendingQueueResult,
    TokenFinish,
};

use super::{
    SharedData, apply_queue_exit_feedback, queue_persistence_context, turn_completion_events,
};

pub fn unavailable_finish_turn_result() -> FinishTurnResult {
    FinishTurnResult {
        removed_token: None,
        has_pending: false,
        mailbox_online: false,
        queue_exit_events: Vec::new(),
        persistence_error: None,
    }
}

pub async fn mailbox_clear_recovery_marker(shared: &SharedData, channel_id: ChannelId) {
    let handle = shared.mailbox(channel_id);
    // A closed actor held no marker; nothing to announce.
    if handle.clear_recovery_marker_or_refused().await.is_err() {
        return;
    }
    // #2443 — graduate the 60s `recovery_started_at < 60s` skip via a
    // deterministic wake-up. Every exit path of the recovery engine
    // (success / failure / cancel / stale-cleanup) funnels through this
    // helper, so a single `mark_done()` here covers all of them. Watchers
    // selecting on `recovery_done.wait()` proceed immediately; the 60s
    // timeout remains as a hook-miss safety net.
    handle.recovery_done().mark_done();
}

#[cfg(unix)]
impl super::shared_data::CapturedMailboxTurn {
    pub(super) async fn release_closed_episode(
        self,
        shared: &Arc<SharedData>,
        actor: Arc<CancelToken>,
        input: String,
        front: Option<(Option<String>, u64, u64)>,
        apply: Box<dyn FnOnce() -> Result<(), String> + Send>,
    ) -> bool {
        let runtime = shared.clone();
        let released_actor = actor.clone();
        let persistence = queue_persistence_context(shared, &ProviderKind::Claude, self.channel);
        let commit = crate::services::turn_orchestrator::ReleaseCommit::VerifiedClosedEpisode {
            input,
            front,
            apply,
            released: Box::new(move || {
                released_actor.mark_completion_cleanup();
                super::saturating_decrement_global_active(&runtime);
            }),
        };
        let result = self
            .mailbox
            .release_turn_lease_if_matches(
                actor,
                serenity::MessageId::new(self.message),
                self.nonce,
                self.before,
                persistence,
                Some(commit),
            )
            .await;
        if result.removed_token.is_none() {
            return false;
        }
        self.mailbox.recovery_done().mark_done();
        true
    }
}

/// Where a judged finish finds the channel's actor.
pub enum MailboxLookup {
    Create,
    /// Recovery's non-creating lookup: an instance-local actor, never the process-global mirror.
    Peek,
}

/// Finishes the channel's turn only while `expected` still keys it: the judged token, or `None`
/// for a judged empty slot. Only a finish that ran marks recovery done and announces completion.
pub async fn mailbox_finish_judged_turn(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    expected: Option<&Arc<CancelToken>>,
    lookup: MailboxLookup,
) -> TokenFinish {
    let finish = finish_judged(shared, provider, channel_id, expected, lookup).await;
    if let TokenFinish::Finished(result) | TokenFinish::NoActiveTurn(result) = &finish {
        turn_completion_events::publish_mailbox_release_completion_event(
            shared, channel_id, None, result,
        );
    }
    finish
}

/// A stop's judged finish: its token release is only observed, never a queue wake, because the
/// stop itself resumes the queue once its own cleanup is done.
pub async fn mailbox_finish_stopped_turn(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    expected: Option<&Arc<CancelToken>>,
    lookup: MailboxLookup,
) -> TokenFinish {
    let finish = finish_judged(shared, provider, channel_id, expected, lookup).await;
    if let TokenFinish::Finished(result) | TokenFinish::NoActiveTurn(result) = &finish
        && result.removed_token.is_some()
    {
        let released = turn_completion_events::TurnCompletionEvent::mailbox_released;
        turn_completion_events::publish_turn_completion_event(shared, released(channel_id, None));
    }
    finish
}

async fn finish_judged(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    expected: Option<&Arc<CancelToken>>,
    lookup: MailboxLookup,
) -> TokenFinish {
    let handle = match lookup {
        MailboxLookup::Create => shared.mailbox(channel_id),
        // No actor is registered in this instance; an entry is removed only on an idle or closed
        // verdict or a dead actor's fallback. A successor admitted after this read is not seen.
        MailboxLookup::Peek => match shared.mailbox_peek(channel_id) {
            Some(handle) => handle,
            None => return TokenFinish::NoMailbox,
        },
    };
    let persistence = queue_persistence_context(shared, provider, channel_id);
    let finish = handle.finish_turn_if_token(expected.cloned(), persistence);
    let finish = finish.await;
    if let TokenFinish::Finished(result) | TokenFinish::NoActiveTurn(result) = &finish {
        apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
        handle.recovery_done().mark_done();
    }
    finish
}

#[cfg(any(test, feature = "test-support"))]
pub async fn mailbox_finish_cancelled_turn(
    shared: &SharedData,
    channel_id: ChannelId,
) -> FinishTurnResult {
    mailbox_finish_cancelled_turn_on(shared, channel_id, None).await
}

/// #5951 — `expected` binds the finish to the actor incarnation that accepted
/// an earlier request (the force purge). A registered actor that is not that
/// incarnation is a successor, and its turn is not this caller's to finish.
pub async fn mailbox_finish_cancelled_turn_on(
    shared: &SharedData,
    channel_id: ChannelId,
    expected: Option<&ChannelMailboxHandle>,
) -> FinishTurnResult {
    let Some(handle) = shared.mailbox_peek(channel_id) else {
        return unavailable_finish_turn_result();
    };
    if expected.is_some_and(|expected| !handle.same_actor(expected)) {
        return unavailable_finish_turn_result();
    }
    let result = handle.finish_cancelled_turn().await;
    if !result.mailbox_online {
        return result;
    }
    apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    if result.removed_token.is_some() {
        handle.recovery_done().mark_done();
    }
    turn_completion_events::publish_mailbox_release_completion_event(
        shared, channel_id, None, &result,
    );
    result
}

pub async fn mailbox_finish_turn(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> FinishTurnResult {
    let handle = shared.mailbox(channel_id);
    let result = handle
        .finish_turn(queue_persistence_context(shared, provider, channel_id))
        .await;
    // Offline: a purge-closed or dead actor finished nothing.
    if !result.mailbox_online {
        return result;
    }
    apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    // #2443 — finish_turn is the success-path exit for the recovery engine
    // (recovery_engine.rs L648). Marking `recovery_done` here covers the
    // "recovery completed normally" branch so the watcher waiting on
    // `recovery_done.wait()` can proceed without waiting for the 60s timeout
    // that the legacy heuristic depended on. The latch is idempotent — if
    // `mailbox_clear_recovery_marker` already ran, this is a no-op.
    handle.recovery_done().mark_done();
    turn_completion_events::publish_mailbox_release_completion_event(
        shared, channel_id, None, &result,
    );
    result
}

/// #3016 — identity-guarded variant of [`mailbox_finish_turn`]. Finalizes the
/// channel's active turn ONLY when the mailbox's current
/// `active_user_message_id` still matches `expected_user_message_id`. Used by
/// the `TurnFinalizer` when the terminal carries a real `user_msg_id` so a
/// stale / channel-only terminal arriving in the narrow window between one
/// turn finalizing and the next turn's `try_start_turn` (or after ledger GC)
/// cannot release the WRONG (newer) turn's token or decrement `global_active`.
/// On mismatch it returns `removed_token = None`, exactly like an idempotent
/// second `mailbox_finish_turn`, so the finalizer's counter-decrement gate is
/// a no-op.
pub async fn mailbox_finish_turn_if_matches(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    expected_user_message_id: serenity::model::id::MessageId,
) -> FinishTurnResult {
    let handle = shared.mailbox(channel_id);
    let result = handle
        .finish_turn_if_matches(
            expected_user_message_id,
            queue_persistence_context(shared, provider, channel_id),
        )
        .await;
    if !result.mailbox_online {
        return result;
    }
    apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    // Mirror `mailbox_finish_turn`: a successful guarded finish is also a
    // recovery-engine success exit. Only mark `recovery_done` when this call
    // actually finalized (removed a token); a mismatch no-op must not free a
    // watcher waiting on a turn that is still live.
    if result.removed_token.is_some() {
        handle.recovery_done().mark_done();
    }
    if result.removed_token.is_some() {
        turn_completion_events::publish_turn_completion_event(
            shared,
            turn_completion_events::TurnCompletionEvent::mailbox_released(
                channel_id,
                Some(expected_user_message_id.get()),
            ),
        );
    }
    result
}

/// Releases only the admitted token when setup ends before bridge guards exist, with no row
/// cleanup or terminal completion. True when this unwind released that token itself.
pub async fn unwind_unstarted_turn(
    shared: &std::sync::Arc<SharedData>,
    channel_id: ChannelId,
    cancel: &std::sync::Arc<crate::services::provider::CancelToken>,
) -> bool {
    let snapshot = super::mailbox_snapshot(shared, channel_id).await;
    let Some(message_id) = snapshot.active_user_message_id else {
        return false;
    };
    let finish =
        mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
            shared,
            &shared.provider,
            channel_id,
            message_id,
            cancel.turn_nonce().map(str::to_owned),
            std::time::Instant::now(),
            Some(cancel.clone()),
        )
        .await;
    let Some(removed) = finish.removed_token else {
        return false;
    };
    removed.mark_completion_cleanup();
    removed
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    super::saturating_decrement_global_active(shared);
    if finish.has_pending {
        super::schedule_deferred_idle_queue_kickoff(
            shared.clone(),
            shared.provider.clone(),
            channel_id,
            "pre_bridge_unwind",
        );
    }
    true
}

async fn mailbox_finish_turn_if_matches_episode_started_before_inner(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    expected_user_message_id: serenity::model::id::MessageId,
    expected_turn_nonce: Option<String>,
    active_started_before: std::time::Instant,
    expected_actor: Option<std::sync::Arc<crate::services::provider::CancelToken>>,
) -> FinishTurnResult {
    let handle = shared.mailbox(channel_id);
    let result = handle
        .finish_turn_if_matches_episode_and_actor_started_before(
            expected_user_message_id,
            expected_turn_nonce,
            active_started_before,
            expected_actor,
            queue_persistence_context(shared, provider, channel_id),
        )
        .await;
    if !result.mailbox_online {
        return result;
    }
    apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    if result.removed_token.is_some() {
        handle.recovery_done().mark_done();
    }
    result
}

pub async fn mailbox_finish_turn_if_matches_episode_started_before(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    expected_user_message_id: serenity::model::id::MessageId,
    expected_turn_nonce: Option<String>,
    active_started_before: std::time::Instant,
) -> FinishTurnResult {
    let result = mailbox_finish_turn_if_matches_episode_started_before_inner(
        shared,
        provider,
        channel_id,
        expected_user_message_id,
        expected_turn_nonce,
        active_started_before,
        None,
    )
    .await;
    turn_completion_events::publish_mailbox_release_completion_event(
        shared,
        channel_id,
        Some(expected_user_message_id.get()),
        &result,
    );
    result
}

pub(in crate::services::discord) async fn mailbox_finish_turn_if_matches_episode_started_before_without_completion(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    expected_user_message_id: serenity::model::id::MessageId,
    expected_turn_nonce: Option<String>,
    active_started_before: std::time::Instant,
) -> FinishTurnResult {
    mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
        shared,
        provider,
        channel_id,
        expected_user_message_id,
        expected_turn_nonce,
        active_started_before,
        None,
    )
    .await
}

pub async fn mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    expected_user_message_id: serenity::model::id::MessageId,
    expected_turn_nonce: Option<String>,
    active_started_before: std::time::Instant,
    expected_actor: Option<std::sync::Arc<crate::services::provider::CancelToken>>,
) -> FinishTurnResult {
    mailbox_finish_turn_if_matches_episode_started_before_inner(
        shared,
        provider,
        channel_id,
        expected_user_message_id,
        expected_turn_nonce,
        active_started_before,
        expected_actor,
    )
    .await
}

pub async fn mailbox_clear_channel(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> ClearChannelResult {
    let handle = shared.mailbox(channel_id);
    let persistence = queue_persistence_context(shared, provider, channel_id);
    let cleared = handle.clear_or_refused(persistence).await;
    super::receipt_settle::settle_v2_drops(
        shared.pg_pool.as_ref(),
        &handle,
        provider.as_str(),
        channel_id,
    )
    .await;
    settle_clear(
        shared,
        channel_id,
        cleared.map(|result| (result, Some(handle))),
    )
    .await
}

/// Idle cleanup's clear: an absent mailbox gets the same durable clear without being recreated.
pub(in crate::services::discord) async fn mailbox_clear_channel_without_spawn(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> ClearChannelResult {
    let persistence = queue_persistence_context(shared, provider, channel_id);
    let cleared = shared
        .mailboxes
        .clear_without_spawn(channel_id, persistence)
        .await;
    settle_clear(shared, channel_id, cleared).await
}

async fn settle_clear(
    shared: &SharedData,
    channel_id: ChannelId,
    cleared: Result<(ClearChannelResult, Option<ChannelMailboxHandle>), MailboxRefusal>,
) -> ClearChannelResult {
    // A purge-closed actor held nothing to clear; an unreachable one may have held anything.
    let (result, handle) = match cleared {
        Ok(cleared) => cleared,
        Err(refusal) => {
            let mut nothing = ClearChannelResult::default();
            nothing.persistence.count_unknown = refusal == MailboxRefusal::Unreachable;
            return nothing;
        }
    };
    super::queue_io::clear_discarded_early(shared, channel_id, &result.discarded_message_ids).await;
    apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    if result.persistence.failed.contains(&"native_input") {
        return result;
    }
    // #2443 — `Clear` is the cancel/teardown exit path. Mark recovery_done so
    // a watcher that subscribed to the recovery latch is freed even when
    // recovery is aborted rather than completed. An absent actor has no latch.
    if let Some(handle) = handle {
        handle.recovery_done().mark_done();
    }
    result
}

pub async fn restitution<Fut>(
    shared: &SharedData,
    channel_id: ChannelId,
    op: impl FnOnce(ChannelMailboxHandle) -> Fut,
) -> HydratePendingQueueResult
where
    Fut: std::future::Future<Output = Result<HydratePendingQueueResult, MailboxRefusal>>,
{
    try_restitution(shared, channel_id, op)
        .await
        .unwrap_or_else(legacy_restitution_refusal)
}

pub async fn try_restitution<Fut>(
    shared: &SharedData,
    channel_id: ChannelId,
    op: impl FnOnce(ChannelMailboxHandle) -> Fut,
) -> Result<HydratePendingQueueResult, MailboxRefusal>
where
    Fut: std::future::Future<Output = Result<HydratePendingQueueResult, MailboxRefusal>>,
{
    shared.mailboxes.with_current_mailbox(channel_id, op).await
}

pub fn legacy_restitution_refusal(refusal: MailboxRefusal) -> HydratePendingQueueResult {
    match refusal {
        MailboxRefusal::Closed => HydratePendingQueueResult {
            persistence_error: Some("mailbox refused restitution after purge".to_string()),
            ..Default::default()
        },
        MailboxRefusal::Unreachable => HydratePendingQueueResult::default(),
    }
}

#[cfg(test)]
mod relay_state_contract_refs {
    #[test]
    fn contract_symbols_exist() {
        let _ = super::mailbox_finish_turn_if_matches_episode_started_before;
        let _ = crate::services::provider::CancelToken::turn_nonce;
        let _ = |snapshot: &crate::services::turn_orchestrator::ChannelMailboxSnapshot| {
            let _ = &snapshot.active_turn_nonce;
        };
    }
}
