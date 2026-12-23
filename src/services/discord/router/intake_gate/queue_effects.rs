use futures::future::BoxFuture;

use super::super::intake_queue_transaction::{
    IntakeQueueCommitEffects, PendingReactionRepair, SoftInterventionSpec,
};
use super::*;
use crate::services::discord::outbound::reaction_control::{
    ReactionControlReplyReason, ensure_queue_reaction_or_fallback_http, send_reaction_control_reply,
};

async fn queued_interventions(
    shared: &SharedData,
    channel: serenity::ChannelId,
) -> Vec<Intervention> {
    if let Some(mailbox) = shared.mailbox_peek(channel)
        && let Ok(Some(items)) = mailbox
            .v2_request(|slot| {
                Ok(slot.as_ref().map(|owner| {
                    let from = owner
                        .snapshot
                        .head_injection
                        .as_ref()
                        .map_or(0, |head| head.members().count());
                    owner
                        .snapshot
                        .items
                        .iter()
                        .skip(from)
                        .cloned()
                        .collect::<Vec<_>>()
                }))
            })
            .await
    {
        let (now, instant) = (std::time::SystemTime::now(), std::time::Instant::now());
        return items
            .into_iter()
            .map(|item| {
                crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                    item, now, instant,
                )
            })
            .collect();
    }
    mailbox_snapshot(shared, channel).await.intervention_queue
}

/// #3182: add the queue-pending reaction (📬 standalone / ➕ merged) and
/// self-heal the late-add race.
///
/// Every `intake_gate` enqueue path adds this reaction AFTER one or more
/// Discord `await`s (placeholder POST, queued-card render, dispatch-guard
/// bookkeeping). During that await the active turn can finish and the
/// queued-dispatch entrypoints (`DiscordGateway::dispatch_queued_turn` /
/// `kickoff_idle_queues`) can dequeue THIS message and run their 📬/➕ reaction
/// drain BEFORE the add lands — stranding the reaction on an
/// already-promoted/processed message (the gate-path analog of the
/// `intake_turn.rs` Surface-3 self-heal, #2036). So after the add await
/// resolves, re-snapshot the mailbox and strip the reaction if the message is
/// no longer queued.
///
/// Validity uses SOURCE MEMBERSHIP — head id OR any `source_message_ids`
/// entry — for BOTH standalone and merged. The head-only rule is correct only
/// for placeholder-card OWNERSHIP (one card per active turn); a merged source
/// `B` that is still queued under a newer head `C` keeps a valid `➕`, so a
/// head-only check would wrongly remove it. Reconciled queue-marker removal is
/// best-effort (no-op when already cleared), and only the calling provider bot's
/// own @me reaction is removed.
pub(super) async fn add_queue_pending_reaction_self_healing(
    ctx: &serenity::Context,
    data: &Data,
    channel_id: serenity::ChannelId,
    user_msg_id: serenity::MessageId,
    emoji: char,
) -> bool {
    let delivered =
        crate::services::discord::turn_view_reconciler::note_intake_queue_marker_added_current(
            &data.shared,
            &ctx.http,
            channel_id,
            user_msg_id,
            emoji,
            "intake_gate_queue_pending",
        )
        .await;
    if !delivered {
        return false;
    }
    let still_queued = {
        queued_interventions(&data.shared, channel_id)
            .await
            .iter()
            .any(|intervention| {
                intervention.message_id == user_msg_id
                    || intervention.source_message_ids.contains(&user_msg_id)
            })
    };
    if !still_queued {
        crate::services::discord::queue_marker::note_removed_current(
            &data.shared,
            &ctx.http,
            channel_id,
            user_msg_id,
            emoji,
            "intake_gate_queue_pending_self_heal",
        )
        .await;
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 🔁 RACE: queue-pending {emoji} reacted after dequeue promotion (channel {}, msg {}); removed stale reaction",
            channel_id,
            user_msg_id
        );
    }
    true
}

pub(super) struct IntakeGateQueueEffects<'a> {
    pub(super) ctx: &'a serenity::Context,
    pub(super) data: &'a Data,
}

async fn notify_pending_reaction_failure_http(
    http: &Arc<serenity::http::Http>,
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    message_id: serenity::MessageId,
) {
    ensure_queue_reaction_or_fallback_http(http, channel_id, shared, message_id, false).await;
}

/// #3903/#4024 — pure verdict for whether a post-enqueue deferred idle-queue
/// drain must run after an intervention actually landed in the mailbox queue.
///
/// Schedule when the enqueue was accepted and no REAL (blocking) turn currently
/// owns the slot. A background/system-injection turn is intentionally treated as
/// non-blocking so queued user work does not strand behind it.
pub(in crate::services::discord::router) fn should_schedule_post_enqueue_idle_drain(
    enqueued: bool,
    has_blocking_active_turn: bool,
) -> bool {
    enqueued && !has_blocking_active_turn
}

impl IntakeQueueCommitEffects for IntakeGateQueueEffects<'_> {
    fn enqueue_soft_intervention(
        &mut self,
        intervention: SoftInterventionSpec,
    ) -> BoxFuture<'_, crate::services::discord::MailboxEnqueueOutcome> {
        Box::pin(async move {
            let channel_id = intervention.channel_id;
            mailbox_enqueue_intervention(
                &self.data.shared,
                &self.data.provider,
                channel_id,
                intervention.into_intervention(),
            )
            .await
        })
    }

    fn apply_pending_reaction(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
        emoji: char,
    ) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            add_queue_pending_reaction_self_healing(
                self.ctx, self.data, channel_id, message_id, emoji,
            )
            .await
        })
    }

    fn repair_queued_source_pending_reaction(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
        policy: super::super::intake_queue_transaction::IntakeQueuePendingReactionPolicy,
    ) -> BoxFuture<'_, Option<PendingReactionRepair>> {
        Box::pin(async move {
            repair_queued_source_pending_reaction_from_mailbox(
                &self.data.shared,
                &self.ctx.http,
                channel_id,
                message_id,
                policy,
            )
            .await
        })
    }

    fn notify_pending_reaction_failure(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
    ) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            notify_pending_reaction_failure_http(
                &self.ctx.http,
                &self.data.shared,
                channel_id,
                message_id,
            )
            .await;
        })
    }

    fn advance_checkpoint(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
    ) -> u64 {
        crate::services::discord::advance_last_message_checkpoint(
            &self.data.shared,
            &self.data.provider,
            channel_id,
            message_id,
        )
    }

    fn schedule_idle_kickoff(&mut self) -> BoxFuture<'_, usize> {
        Box::pin(async move {
            crate::services::discord::kickoff_idle_queues(
                self.ctx,
                &self.data.shared,
                &self.data.token,
                &self.data.provider,
            )
            .await
        })
    }
}

async fn repair_queued_source_pending_reaction_from_mailbox(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: serenity::ChannelId,
    message_id: serenity::MessageId,
    policy: super::super::intake_queue_transaction::IntakeQueuePendingReactionPolicy,
) -> Option<PendingReactionRepair> {
    let queue = queued_interventions(shared, channel_id).await;
    let intervention = queue.iter().find(|intervention| {
        intervention.message_id == message_id
            || intervention.source_message_ids.contains(&message_id)
    })?;
    let first_source = intervention
        .source_message_ids
        .first()
        .copied()
        .unwrap_or(intervention.message_id);
    let queued_generation = intervention
        .source_message_queued_generations()
        .into_iter()
        .find(|source| source.message_id == message_id)?
        .queued_generation;
    let emoji = match policy {
        super::super::intake_queue_transaction::IntakeQueuePendingReactionPolicy::QueueState => {
            if first_source == message_id {
                crate::services::discord::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION
            } else {
                crate::services::discord::queue_reactions::QUEUE_MERGED_PENDING_REACTION
            }
        }
        super::super::intake_queue_transaction::IntakeQueuePendingReactionPolicy::Static(emoji) => {
            emoji
        }
    };
    let delivered = crate::services::discord::queue_marker::note_added_queued_generation(
        shared,
        http,
        channel_id,
        message_id,
        emoji,
        queued_generation,
        "intake_gate_queue_pending",
    )
    .await;
    if delivered {
        let still_queued =
            queued_interventions(shared, channel_id)
                .await
                .iter()
                .any(|intervention| {
                    intervention.message_id == message_id
                        || intervention.source_message_ids.contains(&message_id)
                });
        if !still_queued {
            crate::services::discord::queue_marker::note_removed_queued_generation(
                shared,
                http,
                channel_id,
                message_id,
                emoji,
                queued_generation,
                "intake_gate_queue_pending_self_heal",
            )
            .await;
            tracing::info!(
                channel_id = channel_id.get(),
                message = message_id.get(),
                emoji = %emoji,
                queued_generation,
                "duplicate queue-pending reaction repaired after dequeue promotion; removed stale reaction"
            );
        }
    }
    Some(PendingReactionRepair { emoji, delivered })
}

#[cfg(test)]
mod duplicate_repair_interleaving_tests {
    use std::time::Instant;

    use super::*;
    use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;

    struct ScopedRuntimeRoot {
        _lock: std::sync::MutexGuard<'static, ()>,
        _temp: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl Drop for ScopedRuntimeRoot {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
                None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
            }
        }
    }

    fn scoped_runtime_root() -> ScopedRuntimeRoot {
        let lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
        let temp = tempfile::tempdir().expect("temp runtime root");
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
        ScopedRuntimeRoot {
            _lock: lock,
            _temp: temp,
            previous,
        }
    }

    fn queued_intervention(
        message_id: serenity::MessageId,
        source_message_ids: Vec<serenity::MessageId>,
        generation: u64,
    ) -> Intervention {
        let source_message_queued_generations = source_message_ids
            .iter()
            .copied()
            .map(|source_id| SourceMessageQueuedGeneration::user_instruction(source_id, generation))
            .collect();
        Intervention {
            author_id: serenity::UserId::new(455_400_000_000_210),
            author_is_bot: false,
            message_id,
            queued_generation: generation,
            source_message_ids,
            source_message_queued_generations,
            source_text_segments: Vec::new(),
            text: "restart duplicate repair".to_string(),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    fn reaction_is_present(
        shared: &SharedData,
        message_id: serenity::MessageId,
        emoji: char,
    ) -> bool {
        shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target.message_id == message_id && op.emoji == emoji)
            .fold(false, |_, op| op.add)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn generation_restart_duplicate_repair_converges_with_stored_queue_exit_owner() {
        let _root = scoped_runtime_root();
        const QUEUED_GENERATION: u64 = 71;
        const RESTARTED_GENERATION: u64 = 72;
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .expect("unshared test state")
            .restart
            .current_generation = RESTARTED_GENERATION;
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let provider = ProviderKind::Claude;
        let channel_id = serenity::ChannelId::new(455_400_000_000_211);
        let message_id = serenity::MessageId::new(455_400_000_000_212);
        let merged_head_id = serenity::MessageId::new(455_400_000_000_213);
        let source_generations = vec![
            SourceMessageQueuedGeneration::user_instruction(message_id, QUEUED_GENERATION),
            SourceMessageQueuedGeneration::user_instruction(merged_head_id, QUEUED_GENERATION),
        ];

        let enqueue =
            crate::services::discord::queue_io::with_post_enqueue_idle_queue_kick_suppressed(
                mailbox_enqueue_intervention(
                    &shared,
                    &provider,
                    channel_id,
                    queued_intervention(
                        merged_head_id,
                        vec![message_id, merged_head_id],
                        QUEUED_GENERATION,
                    ),
                ),
            )
            .await;
        assert!(enqueue.enqueued);
        let duplicate =
            crate::services::discord::queue_io::with_post_enqueue_idle_queue_kick_suppressed(
                mailbox_enqueue_intervention(
                    &shared,
                    &provider,
                    channel_id,
                    queued_intervention(message_id, vec![message_id], RESTARTED_GENERATION),
                ),
            )
            .await;
        assert_eq!(
            duplicate.refusal_reason,
            Some(crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued),
            "the G+1 delivery must take the duplicate-repair path for merged non-head M"
        );
        crate::services::discord::turn_view_reconciler::note_intake_queue_marker_added(
            &shared,
            &http,
            channel_id,
            message_id,
            QUEUED_GENERATION,
            crate::services::discord::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            "test_seed_generation_g_queue_marker",
        )
        .await;

        let repaired = repair_queued_source_pending_reaction_from_mailbox(
            &shared,
            &http,
            channel_id,
            message_id,
            super::super::super::intake_queue_transaction::IntakeQueuePendingReactionPolicy::QueueState,
        )
        .await;
        assert_eq!(
            repaired,
            Some(PendingReactionRepair {
                emoji: '📬',
                delivered: true,
            })
        );

        crate::services::discord::queue_marker::drain_dispatched_queue_markers(
            &shared,
            &http,
            channel_id,
            merged_head_id,
            &source_generations,
        )
        .await;

        assert!(
            !reaction_is_present(&shared, message_id, '📬'),
            "a G+1 duplicate repair must remain removable by the queue entry's stored generation G"
        );
    }
}
