mod queue_payload;

use futures::future::BoxFuture;
use poise::serenity_prelude as serenity;

use super::super::{Intervention, MailboxEnqueueOutcome};
use crate::services::turn_orchestrator::EnqueueRefusalReason;

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum IntakeQueueCommitSource {
        BusyActiveTurn => "busy_active_turn",
        ReconcileGate => "reconcile_gate",
        DrainMode => "drain_mode",
        IdleBacklog => "idle_backlog",
    }
    fn as_str(self) -> &'static str
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IntakeQueueIdleKickoffPolicy {
    Never,
    AlwaysAfterAttempt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IntakeQueuePendingReactionPolicy {
    QueueState,
    Static(char),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PendingReactionRepair {
    pub(super) emoji: char,
    pub(super) delivered: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct IntakeQueueCommitOptions {
    pub(super) pending_reaction: IntakeQueuePendingReactionPolicy,
    pub(super) advance_checkpoint: bool,
    pub(super) idle_kickoff: IntakeQueueIdleKickoffPolicy,
}

impl IntakeQueueCommitOptions {
    pub(super) fn idle_backlog() -> Self {
        Self {
            idle_kickoff: IntakeQueueIdleKickoffPolicy::AlwaysAfterAttempt,
            ..Self::default()
        }
    }
}

impl Default for IntakeQueueCommitOptions {
    fn default() -> Self {
        Self {
            pending_reaction: IntakeQueuePendingReactionPolicy::QueueState,
            advance_checkpoint: true,
            idle_kickoff: IntakeQueueIdleKickoffPolicy::Never,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct SoftInterventionSpec {
    pub(super) channel_id: serenity::ChannelId,
    pub(super) author_id: serenity::UserId,
    pub(super) author_is_bot: bool,
    pub(super) verified_human_origin: bool,
    pub(super) message_id: serenity::MessageId,
    pub(super) text: String,
    pub(super) reply_context: Option<String>,
    pub(super) has_reply_boundary: bool,
    pub(super) merge_consecutive: bool,
    pub(super) pending_uploads:
        crate::services::cluster::attachment_transfer::uploads::PendingUploads,
}

impl SoftInterventionSpec {
    pub(super) fn into_intervention(self) -> Intervention {
        let mut intervention = super::response_format::build_race_requeued_intervention(
            self.author_id,
            self.message_id,
            self.text,
            false,
            self.reply_context,
            self.has_reply_boundary,
            self.merge_consecutive,
            self.pending_uploads,
        );
        intervention.author_is_bot = self.author_is_bot;
        intervention.with_verified_human_origin(self.verified_human_origin)
    }
}

#[derive(Clone, Debug)]
pub(super) struct SoftInterventionCommitRequest {
    pub(super) source: IntakeQueueCommitSource,
    pub(super) intervention: SoftInterventionSpec,
    pub(super) options: IntakeQueueCommitOptions,
}

impl SoftInterventionCommitRequest {
    fn channel_id(&self) -> serenity::ChannelId {
        self.intervention.channel_id
    }

    fn message_id(&self) -> serenity::MessageId {
        self.intervention.message_id
    }
}

#[derive(Clone, Debug)]
pub(super) struct IntakeQueueCommitOutcome {
    pub(super) channel_id: serenity::ChannelId,
    pub(super) message_id: serenity::MessageId,
    pub(super) mailbox_outcome: MailboxEnqueueOutcome,
    checkpoint_advanced_to: Option<u64>,
}

impl IntakeQueueCommitOutcome {
    pub(super) fn accepted(&self) -> bool {
        self.mailbox_outcome.enqueued && !self.failed()
    }

    pub(super) fn failed(&self) -> bool {
        self.mailbox_outcome.persistence_error.is_some()
    }

    pub(super) fn checkpoint_advanced(&self) -> bool {
        self.checkpoint_advanced_to.is_some()
    }
}

pub(super) trait IntakeQueueCommitEffects {
    fn enqueue_soft_intervention(
        &mut self,
        intervention: SoftInterventionSpec,
    ) -> BoxFuture<'_, MailboxEnqueueOutcome>;

    fn apply_pending_reaction(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
        emoji: char,
    ) -> BoxFuture<'_, bool>;

    fn repair_queued_source_pending_reaction(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
        policy: IntakeQueuePendingReactionPolicy,
    ) -> BoxFuture<'_, Option<PendingReactionRepair>>;

    fn notify_pending_reaction_failure(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
    ) -> BoxFuture<'_, ()>;

    fn advance_checkpoint(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
    ) -> u64;

    fn schedule_idle_kickoff(&mut self) -> BoxFuture<'_, usize>;
}

pub(super) async fn commit_soft_intervention_transaction<E>(
    effects: &mut E,
    request: SoftInterventionCommitRequest,
) -> IntakeQueueCommitOutcome
where
    E: IntakeQueueCommitEffects,
{
    let channel_id = request.channel_id();
    let message_id = request.message_id();
    let source = request.source;
    let options = request.options;
    let intervention = request.intervention.mark_raw();
    let save = crate::logging::intake_stage::Span::start(message_id.get(), "queue_commit");
    let mailbox_outcome = effects.enqueue_soft_intervention(intervention).await;
    let mut outcome = IntakeQueueCommitOutcome {
        channel_id,
        message_id,
        mailbox_outcome,
        checkpoint_advanced_to: None,
    };
    let accepted = outcome.accepted();
    let failed = outcome.failed();
    let refusal_reason = outcome.mailbox_outcome.refusal_reason;
    let duplicate = refusal_reason == Some(EnqueueRefusalReason::SourceIdAlreadyQueued);
    let merged = outcome.mailbox_outcome.merged;
    let (status, stage) = if failed {
        ("failed", "storage_failed")
    } else if accepted && merged {
        ("enqueued", "merged")
    } else if accepted {
        ("enqueued", "enqueued")
    } else if duplicate {
        ("refused", "already_queued")
    } else {
        ("refused", "refused")
    };
    save.finish(stage);

    let mut steps = Vec::new();
    if outcome.mailbox_outcome.enqueued {
        steps.push("mailbox_enqueued");
    }
    let repair = if accepted {
        let emoji = match options.pending_reaction {
            IntakeQueuePendingReactionPolicy::QueueState => {
                super::super::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION
            }
            IntakeQueuePendingReactionPolicy::Static(emoji) => emoji,
        };
        Some(PendingReactionRepair {
            emoji,
            delivered: effects
                .apply_pending_reaction(channel_id, message_id, emoji)
                .await,
        })
    } else if !failed && duplicate {
        effects
            .repair_queued_source_pending_reaction(channel_id, message_id, options.pending_reaction)
            .await
    } else {
        None
    };
    let pending_reaction = match repair {
        Some(PendingReactionRepair {
            emoji,
            delivered: true,
        }) => {
            steps.push("pending_reaction_applied");
            format!("apply:{emoji}")
        }
        Some(PendingReactionRepair {
            delivered: false, ..
        }) => {
            effects
                .notify_pending_reaction_failure(channel_id, message_id)
                .await;
            "skip:failed".to_string()
        }
        None if failed => "skip:failed".to_string(),
        None => "skip:refused".to_string(),
    };

    if accepted && options.advance_checkpoint {
        outcome.checkpoint_advanced_to = Some(effects.advance_checkpoint(channel_id, message_id));
        steps.push("checkpoint_advanced");
    }
    if options.idle_kickoff == IntakeQueueIdleKickoffPolicy::AlwaysAfterAttempt {
        effects.schedule_idle_kickoff().await;
        steps.push("idle_kickoff_scheduled");
    }

    let committed_steps = if steps.is_empty() {
        "none".to_string()
    } else {
        steps.join(",")
    };
    let refusal_reason = if !failed && !accepted {
        refusal_reason
            .map(EnqueueRefusalReason::as_str)
            .unwrap_or("none")
    } else {
        "none"
    };
    let persistence_error = outcome
        .mailbox_outcome
        .persistence_error
        .as_deref()
        .unwrap_or("none");
    macro_rules! log_commit {
        ($level:ident, $message:literal) => {
            tracing::$level!(
                channel_id = channel_id.get(),
                message_id = message_id.get(),
                source = source.as_str(),
                outcome = status,
                committed_steps = committed_steps.as_str(),
                pending_reaction = pending_reaction.as_str(),
                refusal_reason,
                persistence_error,
                $message
            )
        };
    }
    if failed {
        log_commit!(
            warn,
            "discord intake queue transaction finished with failed commit"
        );
    } else {
        log_commit!(info, "discord intake queue transaction committed");
    }
    outcome
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    struct FakeEffects {
        enqueue_outcome: MailboxEnqueueOutcome,
        reactions: Vec<(serenity::ChannelId, serenity::MessageId, char)>,
        reaction_succeeds: bool,
        repair_reaction: Option<char>,
        fallback_notices: Vec<(serenity::ChannelId, serenity::MessageId)>,
        checkpoints: Vec<(serenity::ChannelId, serenity::MessageId)>,
        idle_kickoffs: usize,
        operations: Vec<&'static str>,
    }

    impl Default for FakeEffects {
        fn default() -> Self {
            Self {
                enqueue_outcome: MailboxEnqueueOutcome::default(),
                reactions: Vec::new(),
                reaction_succeeds: true,
                repair_reaction: None,
                fallback_notices: Vec::new(),
                checkpoints: Vec::new(),
                idle_kickoffs: 0,
                operations: Vec::new(),
            }
        }
    }

    impl IntakeQueueCommitEffects for FakeEffects {
        fn enqueue_soft_intervention(
            &mut self,
            intervention: SoftInterventionSpec,
        ) -> BoxFuture<'_, MailboxEnqueueOutcome> {
            Box::pin(async move {
                self.operations.push("enqueue");
                let outcome = self.enqueue_outcome.clone();
                drop(intervention);
                outcome
            })
        }

        fn apply_pending_reaction(
            &mut self,
            channel_id: serenity::ChannelId,
            message_id: serenity::MessageId,
            emoji: char,
        ) -> BoxFuture<'_, bool> {
            Box::pin(async move {
                self.operations.push("reaction");
                self.reactions.push((channel_id, message_id, emoji));
                self.reaction_succeeds
            })
        }

        fn repair_queued_source_pending_reaction(
            &mut self,
            channel_id: serenity::ChannelId,
            message_id: serenity::MessageId,
            policy: IntakeQueuePendingReactionPolicy,
        ) -> BoxFuture<'_, Option<PendingReactionRepair>> {
            Box::pin(async move {
                let emoji = match policy {
                    IntakeQueuePendingReactionPolicy::QueueState => self.repair_reaction?,
                    IntakeQueuePendingReactionPolicy::Static(emoji) => emoji,
                };
                self.operations.push("repair");
                self.reactions.push((channel_id, message_id, emoji));
                Some(PendingReactionRepair {
                    emoji,
                    delivered: self.reaction_succeeds,
                })
            })
        }

        fn notify_pending_reaction_failure(
            &mut self,
            channel_id: serenity::ChannelId,
            message_id: serenity::MessageId,
        ) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                self.operations.push("notice");
                self.fallback_notices.push((channel_id, message_id));
            })
        }

        fn advance_checkpoint(
            &mut self,
            channel_id: serenity::ChannelId,
            message_id: serenity::MessageId,
        ) -> u64 {
            self.operations.push("checkpoint");
            self.checkpoints.push((channel_id, message_id));
            message_id.get()
        }

        fn schedule_idle_kickoff(&mut self) -> BoxFuture<'_, usize> {
            Box::pin(async move {
                self.operations.push("kickoff");
                self.idle_kickoffs += 1;
                self.idle_kickoffs
            })
        }
    }

    fn request(options: IntakeQueueCommitOptions) -> SoftInterventionCommitRequest {
        SoftInterventionCommitRequest {
            source: IntakeQueueCommitSource::BusyActiveTurn,
            intervention: SoftInterventionSpec {
                channel_id: serenity::ChannelId::new(42),
                author_id: serenity::UserId::new(7),
                author_is_bot: false,
                verified_human_origin: false,
                message_id: serenity::MessageId::new(100),
                text: "hello".to_string(),
                reply_context: None,
                has_reply_boundary: false,
                merge_consecutive: true,
                pending_uploads: Vec::new(),
            },
            options,
        }
    }

    #[tokio::test]
    async fn accepted_commit_applies_reaction_and_advances_checkpoint() {
        let queue = IntakeQueueCommitOptions::default();
        let fixed = IntakeQueueCommitOptions {
            pending_reaction: IntakeQueuePendingReactionPolicy::Static('🔄'),
            ..queue
        };
        let channel = serenity::ChannelId::new(42);
        let message = serenity::MessageId::new(100);
        let queued = (channel, message, '📬');
        let custom = (channel, message, '🔄');

        for (options, merged, reaction_succeeds, reactions) in [
            (queue, false, true, vec![queued]),
            (queue, true, true, vec![queued]),
            (fixed, false, true, vec![custom]),
            (queue, false, false, vec![queued]),
            (fixed, true, false, vec![custom]),
        ] {
            let mut effects = FakeEffects {
                enqueue_outcome: MailboxEnqueueOutcome {
                    enqueued: true,
                    merged,
                    ..Default::default()
                },
                reaction_succeeds,
                ..Default::default()
            };
            let outcome =
                commit_soft_intervention_transaction(&mut effects, request(options)).await;

            let (notices, operations) = if reaction_succeeds {
                (vec![], vec!["enqueue", "reaction", "checkpoint"])
            } else {
                (
                    vec![(channel, message)],
                    vec!["enqueue", "reaction", "notice", "checkpoint"],
                )
            };
            assert!(outcome.accepted());
            assert_eq!(outcome.mailbox_outcome.merged, merged);
            assert_eq!(effects.reactions, reactions);
            assert_eq!(effects.fallback_notices, notices);
            assert_eq!(effects.checkpoints, [(channel, message)]);
            assert_eq!(outcome.checkpoint_advanced_to, Some(message.get()));
            assert_eq!(effects.operations, operations);
        }
    }

    #[tokio::test]
    async fn persistence_failure_does_not_emit_misleading_reaction_or_checkpoint() {
        let mut effects = FakeEffects {
            enqueue_outcome: MailboxEnqueueOutcome {
                enqueued: true,
                merged: false,
                refusal_reason: None,
                persistence_error: Some("disk unavailable".to_string()),
                owner_pending: false,
            },
            ..FakeEffects::default()
        };

        let outcome =
            commit_soft_intervention_transaction(&mut effects, request(Default::default())).await;

        assert!(outcome.failed());
        assert!(effects.reactions.is_empty());
        assert!(
            effects.fallback_notices.is_empty(),
            "an intervention that was not durably queued must not claim queue admission"
        );
        assert!(effects.checkpoints.is_empty());
        assert!(outcome.mailbox_outcome.enqueued);
        assert!(!outcome.checkpoint_advanced());
        assert_eq!(effects.operations, ["enqueue"]);
    }

    #[tokio::test]
    async fn idle_backlog_duplicate_repairs_reaction_then_kicks_without_checkpoint() {
        for delivered in [true, false] {
            let mut effects = FakeEffects {
                enqueue_outcome: MailboxEnqueueOutcome {
                    refusal_reason: Some(EnqueueRefusalReason::SourceIdAlreadyQueued),
                    ..Default::default()
                },
                reaction_succeeds: delivered,
                repair_reaction: Some('📬'),
                ..Default::default()
            };
            let outcome = commit_soft_intervention_transaction(
                &mut effects,
                request(IntakeQueueCommitOptions::idle_backlog()),
            )
            .await;
            assert!(!outcome.accepted());
            assert!(!outcome.failed());
            assert!(!outcome.checkpoint_advanced());
            assert_eq!(
                effects.reactions,
                [(
                    serenity::ChannelId::new(42),
                    serenity::MessageId::new(100),
                    '📬'
                )]
            );
            assert!(effects.checkpoints.is_empty());
            assert_eq!(effects.idle_kickoffs, 1);
            assert_eq!(effects.fallback_notices.len(), usize::from(!delivered));
            assert_eq!(
                effects.operations,
                if delivered {
                    vec!["enqueue", "repair", "kickoff"]
                } else {
                    vec!["enqueue", "repair", "notice", "kickoff"]
                }
            );
        }
        let mut effects = FakeEffects {
            enqueue_outcome: MailboxEnqueueOutcome {
                persistence_error: Some("disk unavailable".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let outcome = commit_soft_intervention_transaction(
            &mut effects,
            request(IntakeQueueCommitOptions::idle_backlog()),
        )
        .await;
        assert!(outcome.failed());
        assert_eq!(effects.operations, ["enqueue", "kickoff"]);
        assert_eq!(effects.idle_kickoffs, 1);
    }
}
