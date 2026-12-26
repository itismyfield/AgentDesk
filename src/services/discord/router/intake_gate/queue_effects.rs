use futures::future::BoxFuture;

use super::super::intake_queue_transaction::{
    IntakeQueueCommitEffects, PendingReactionRepair, SoftInterventionSpec,
};
use super::*;
use crate::services::discord::outbound::reaction_control::ensure_queue_reaction_or_fallback_http;

async fn queued_interventions(
    shared: &SharedData,
    channel: serenity::ChannelId,
) -> Result<Vec<Intervention>, String> {
    let mailbox = shared
        .mailbox_peek(channel)
        .ok_or("input owner unavailable")?;
    let items = mailbox
        .v2_request(|slot| {
            let owner = slot.as_ref().ok_or("input owner unavailable")?;
            let from = owner
                .snapshot
                .head_injection
                .as_ref()
                .map_or(0, |head| head.members().count());
            Ok(owner
                .snapshot
                .items
                .iter()
                .skip(from)
                .cloned()
                .collect::<Vec<_>>())
        })
        .await?;
    let (now, instant) = (std::time::SystemTime::now(), std::time::Instant::now());
    Ok(items
        .into_iter()
        .map(|item| {
            crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                item, now, instant,
            )
        })
        .collect())
}

pub(in crate::services::discord::router) async fn original_still_queued(
    shared: &SharedData,
    channel: serenity::ChannelId,
    message: serenity::MessageId,
) -> bool {
    queued_interventions(shared, channel)
        .await
        .map(|items| {
            items.iter().any(|item| {
                item.message_id == message || item.source_message_ids.contains(&message)
            })
        })
        .unwrap_or(true)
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

impl IntakeQueueCommitEffects for IntakeGateQueueEffects<'_> {
    fn enqueue_soft_intervention(
        &mut self,
        intervention: SoftInterventionSpec,
    ) -> BoxFuture<'_, crate::services::discord::MailboxEnqueueOutcome> {
        Box::pin(async move {
            let channel_id = intervention.channel_id;
            let human = !intervention.author_is_bot;
            let outcome = mailbox_enqueue_intervention(
                &self.data.shared,
                &self.data.provider,
                channel_id,
                intervention.into_intervention(),
            )
            .await;
            if human && outcome.enqueued && outcome.persistence_error.is_none() {
                self.data.shared.note_live_history(channel_id);
            }
            outcome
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
}

async fn repair_queued_source_pending_reaction_from_mailbox(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: serenity::ChannelId,
    message_id: serenity::MessageId,
    policy: super::super::intake_queue_transaction::IntakeQueuePendingReactionPolicy,
) -> Option<PendingReactionRepair> {
    let queue = queued_interventions(shared, channel_id).await.ok()?;
    let intervention = queue.iter().find(|intervention| {
        intervention.message_id == message_id
            || intervention.source_message_ids.contains(&message_id)
    })?;
    let queued_generation = intervention
        .source_message_queued_generations()
        .into_iter()
        .find(|source| source.message_id == message_id)?
        .queued_generation;
    let emoji = match policy {
        super::super::intake_queue_transaction::IntakeQueuePendingReactionPolicy::QueueState => {
            crate::services::discord::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION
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
        let still_queued = original_still_queued(shared, channel_id, message_id).await;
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

        let mailbox = shared.mailbox(channel_id);
        mailbox
            .v2_ensure_channel(&shared.queue_persistence_context(&provider), channel_id)
            .await
            .unwrap();
        let original = queued_intervention(
            merged_head_id,
            vec![message_id, merged_head_id],
            QUEUED_GENERATION,
        );
        let input = crate::services::discord::queue_io::input_owner::ingress::original(
            &provider, channel_id, None, &original,
        )
        .unwrap();
        assert!(matches!(
            input.admit(&mailbox).await,
            crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
        ));
        #[cfg(unix)]
        {
            let duplicate = mailbox_enqueue_intervention(
                &shared,
                &provider,
                channel_id,
                queued_intervention(message_id, vec![message_id], RESTARTED_GENERATION),
            )
            .await;
            assert_eq!(
                duplicate.refusal_reason,
                Some(
                    crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued
                ),
                "the G+1 delivery must take the duplicate-repair path for merged non-head M"
            );
        }
        #[cfg(not(unix))]
        {
            let input = crate::services::discord::queue_io::input_owner::ingress::original(
                &provider,
                channel_id,
                None,
                &queued_intervention(message_id, vec![message_id], RESTARTED_GENERATION),
            )
            .unwrap();
            use crate::services::turn_orchestrator::queued_head::{
                v2::source_admission::Admitted, v2_types::InputLocation,
            };
            assert!(matches!(
                mailbox
                    .v2_admit_ticket(input.item, input.ticket.as_str().to_string())
                    .await,
                Ok(Admitted::Duplicate)
            ));
            assert!(matches!(
                mailbox.v2_input_location(message_id.get()).await.unwrap(),
                InputLocation::Queued
            ));
            assert_eq!(
                mailbox
                    .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.len()))
                    .await
                    .unwrap(),
                1
            );
        }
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

        crate::services::discord::queue_marker::start_and_drain_kickoff_markers(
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
