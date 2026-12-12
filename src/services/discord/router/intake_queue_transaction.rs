mod queue_payload;

use std::time::Instant;

use async_trait::async_trait;
use poise::serenity_prelude as serenity;

use super::super::{Intervention, InterventionMode, MailboxEnqueueOutcome};
use crate::services::turn_orchestrator::EnqueueRefusalReason;
use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum IntakeQueueCommitSource {
        BusyActiveTurn => "busy_active_turn",
        ThreadGuard => "thread_guard",
        DispatchGuard => "dispatch_guard",
        ReconcileGate => "reconcile_gate",
        DrainMode => "drain_mode",
        IdleBacklog => "idle_backlog",
    }
    fn as_str(self) -> &'static str
);

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum IntakeQueueAuthorClass {
        Human => "human",
        AllowedBot => "allowed_bot",
        OtherBot => "other_bot",
    }
    fn as_str(self) -> &'static str
);

impl IntakeQueueAuthorClass {
    pub(super) fn from_flags(author_is_bot: bool, is_allowed_bot: bool) -> Self {
        if is_allowed_bot {
            Self::AllowedBot
        } else if author_is_bot {
            Self::OtherBot
        } else {
            Self::Human
        }
    }
}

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
    pub(super) defer_pending_reaction: bool,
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
            defer_pending_reaction: false,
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
    pub(super) author_is_allowed_automation: bool,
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
        let queued_generation = crate::services::discord::runtime_store::process_generation();
        let source_generation = if self.author_is_bot || self.author_is_allowed_automation {
            SourceMessageQueuedGeneration::new(self.message_id, queued_generation)
        } else {
            SourceMessageQueuedGeneration::user_instruction(self.message_id, queued_generation)
        };
        Intervention {
            author_id: self.author_id,
            author_is_bot: self.author_is_bot,
            message_id: self.message_id,
            queued_generation,
            source_message_ids: vec![self.message_id],
            source_message_queued_generations: vec![source_generation],
            source_text_segments: Vec::new(),
            text: self.text,
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: self.reply_context,
            has_reply_boundary: self.has_reply_boundary,
            merge_consecutive: self.merge_consecutive,
            pending_uploads: self.pending_uploads,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct SoftInterventionCommitRequest {
    pub(super) source: IntakeQueueCommitSource,
    pub(super) author_class: IntakeQueueAuthorClass,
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

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum IntakeQueueCommittedStep {
        MailboxEnqueued => "mailbox_enqueued",
        PendingReactionApplied => "pending_reaction_applied",
        CheckpointAdvanced => "checkpoint_advanced",
        IdleKickoffScheduled => "idle_kickoff_scheduled",
    }
    fn as_str(self) -> &'static str
);

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum PendingReactionSkipReason {
        Disabled => "disabled",
        Refused => "refused",
        Failed => "failed",
    }
    fn as_str(self) -> &'static str
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PendingReactionDecision {
    Apply(char),
    Skip(PendingReactionSkipReason),
}

impl PendingReactionDecision {
    fn as_log_value(self) -> String {
        match self {
            Self::Apply(emoji) => format!("apply:{emoji}"),
            Self::Skip(reason) => format!("skip:{}", reason.as_str()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum IntakeQueueCommitStatus {
    Enqueued {
        merged: bool,
    },
    Refused {
        reason: Option<EnqueueRefusalReason>,
    },
    Failed {
        error: String,
    },
}

impl IntakeQueueCommitStatus {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Enqueued { .. } => "enqueued",
            Self::Refused { .. } => "refused",
            Self::Failed { .. } => "failed",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct IntakeQueueCommitOutcome {
    pub(super) channel_id: serenity::ChannelId,
    pub(super) message_id: serenity::MessageId,
    pub(super) source: IntakeQueueCommitSource,
    pub(super) author_class: IntakeQueueAuthorClass,
    pub(super) status: IntakeQueueCommitStatus,
    pub(super) mailbox_outcome: MailboxEnqueueOutcome,
    pub(super) pending_reaction: PendingReactionDecision,
    pub(super) committed_steps: Vec<IntakeQueueCommittedStep>,
    pub(super) checkpoint_advanced_to: Option<u64>,
    pub(super) idle_kickoff_started_count: Option<usize>,
}

impl IntakeQueueCommitOutcome {
    pub(super) fn accepted(&self) -> bool {
        matches!(self.status, IntakeQueueCommitStatus::Enqueued { .. })
    }

    pub(super) fn failed(&self) -> bool {
        matches!(self.status, IntakeQueueCommitStatus::Failed { .. })
    }

    pub(super) fn merged(&self) -> bool {
        matches!(
            self.status,
            IntakeQueueCommitStatus::Enqueued { merged: true }
        )
    }

    pub(super) fn refusal_reason(&self) -> Option<EnqueueRefusalReason> {
        match self.status {
            IntakeQueueCommitStatus::Refused { reason } => reason,
            _ => None,
        }
    }

    pub(super) fn checkpoint_advanced(&self) -> bool {
        self.checkpoint_advanced_to.is_some()
    }

    fn committed_steps_log_value(&self) -> String {
        if self.committed_steps.is_empty() {
            return "none".to_string();
        }
        self.committed_steps
            .iter()
            .map(|step| step.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }
}

#[async_trait]
pub(super) trait IntakeQueueCommitEffects {
    async fn enqueue_soft_intervention(
        &mut self,
        intervention: SoftInterventionSpec,
    ) -> MailboxEnqueueOutcome;

    async fn apply_pending_reaction(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
        emoji: char,
    ) -> bool;

    async fn repair_queued_source_pending_reaction(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
        policy: IntakeQueuePendingReactionPolicy,
    ) -> Option<PendingReactionRepair>;

    async fn notify_pending_reaction_failure(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
    );

    fn advance_checkpoint(
        &mut self,
        channel_id: serenity::ChannelId,
        message_id: serenity::MessageId,
    ) -> u64;

    async fn schedule_idle_kickoff(&mut self) -> usize;
}

pub(super) fn queue_pending_reaction_for(outcome: &MailboxEnqueueOutcome) -> char {
    if outcome.merged {
        super::super::queue_reactions::QUEUE_MERGED_PENDING_REACTION
    } else {
        super::super::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION
    }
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
    let author_class = request.author_class;
    let options = request.options;
    let intervention = request.intervention.mark_raw();
    let mailbox_outcome = effects.enqueue_soft_intervention(intervention).await;

    let status = classify_mailbox_outcome(&mailbox_outcome);
    let mut outcome = IntakeQueueCommitOutcome {
        channel_id,
        message_id,
        source,
        author_class,
        status,
        mailbox_outcome,
        pending_reaction: PendingReactionDecision::Skip(PendingReactionSkipReason::Disabled),
        committed_steps: Vec::new(),
        checkpoint_advanced_to: None,
        idle_kickoff_started_count: None,
    };

    if outcome.mailbox_outcome.enqueued {
        outcome
            .committed_steps
            .push(IntakeQueueCommittedStep::MailboxEnqueued);
    }

    match outcome.status {
        IntakeQueueCommitStatus::Enqueued { .. } => {
            match (options.defer_pending_reaction, options.pending_reaction) {
                (true, _) => {}
                (false, IntakeQueuePendingReactionPolicy::QueueState) => {
                    let emoji = queue_pending_reaction_for(&outcome.mailbox_outcome);
                    if effects
                        .apply_pending_reaction(channel_id, message_id, emoji)
                        .await
                    {
                        outcome.pending_reaction = PendingReactionDecision::Apply(emoji);
                        outcome
                            .committed_steps
                            .push(IntakeQueueCommittedStep::PendingReactionApplied);
                    } else {
                        outcome.pending_reaction =
                            PendingReactionDecision::Skip(PendingReactionSkipReason::Failed);
                        effects
                            .notify_pending_reaction_failure(channel_id, message_id)
                            .await;
                    }
                }
                (false, IntakeQueuePendingReactionPolicy::Static(emoji)) => {
                    if effects
                        .apply_pending_reaction(channel_id, message_id, emoji)
                        .await
                    {
                        outcome.pending_reaction = PendingReactionDecision::Apply(emoji);
                        outcome
                            .committed_steps
                            .push(IntakeQueueCommittedStep::PendingReactionApplied);
                    } else {
                        outcome.pending_reaction =
                            PendingReactionDecision::Skip(PendingReactionSkipReason::Failed);
                        effects
                            .notify_pending_reaction_failure(channel_id, message_id)
                            .await;
                    }
                }
            }

            if options.advance_checkpoint {
                let checkpoint = effects.advance_checkpoint(channel_id, message_id);
                outcome.checkpoint_advanced_to = Some(checkpoint);
                outcome
                    .committed_steps
                    .push(IntakeQueueCommittedStep::CheckpointAdvanced);
            }
        }
        IntakeQueueCommitStatus::Refused { reason } => {
            let repair = if !options.defer_pending_reaction
                && reason == Some(EnqueueRefusalReason::SourceIdAlreadyQueued)
            {
                effects
                    .repair_queued_source_pending_reaction(
                        channel_id,
                        message_id,
                        options.pending_reaction,
                    )
                    .await
            } else {
                None
            };
            match repair {
                Some(PendingReactionRepair {
                    emoji,
                    delivered: true,
                }) => {
                    outcome.pending_reaction = PendingReactionDecision::Apply(emoji);
                    outcome
                        .committed_steps
                        .push(IntakeQueueCommittedStep::PendingReactionApplied);
                }
                Some(PendingReactionRepair {
                    delivered: false, ..
                }) => {
                    outcome.pending_reaction =
                        PendingReactionDecision::Skip(PendingReactionSkipReason::Failed);
                    effects
                        .notify_pending_reaction_failure(channel_id, message_id)
                        .await;
                }
                None => {
                    outcome.pending_reaction =
                        PendingReactionDecision::Skip(PendingReactionSkipReason::Refused);
                }
            }
        }
        IntakeQueueCommitStatus::Failed { .. } => {
            outcome.pending_reaction =
                PendingReactionDecision::Skip(PendingReactionSkipReason::Failed);
        }
    }

    let should_schedule_idle_kickoff = match options.idle_kickoff {
        IntakeQueueIdleKickoffPolicy::Never => false,
        IntakeQueueIdleKickoffPolicy::AlwaysAfterAttempt => true,
    };
    if should_schedule_idle_kickoff {
        let started = effects.schedule_idle_kickoff().await;
        outcome.idle_kickoff_started_count = Some(started);
        outcome
            .committed_steps
            .push(IntakeQueueCommittedStep::IdleKickoffScheduled);
    }

    log_commit_outcome(&outcome);
    outcome
}

fn classify_mailbox_outcome(outcome: &MailboxEnqueueOutcome) -> IntakeQueueCommitStatus {
    if let Some(error) = outcome.persistence_error.as_ref() {
        return IntakeQueueCommitStatus::Failed {
            error: error.clone(),
        };
    }
    if outcome.enqueued {
        IntakeQueueCommitStatus::Enqueued {
            merged: outcome.merged,
        }
    } else {
        IntakeQueueCommitStatus::Refused {
            reason: outcome.refusal_reason,
        }
    }
}

fn log_commit_outcome(outcome: &IntakeQueueCommitOutcome) {
    let committed_steps = outcome.committed_steps_log_value();
    let pending_reaction = outcome.pending_reaction.as_log_value();
    let refusal_reason = outcome
        .refusal_reason()
        .map(EnqueueRefusalReason::as_str)
        .unwrap_or("none");
    let persistence_error = outcome
        .mailbox_outcome
        .persistence_error
        .as_deref()
        .unwrap_or("none");

    match outcome.status {
        IntakeQueueCommitStatus::Failed { .. } => {
            tracing::warn!(
                channel_id = outcome.channel_id.get(),
                message_id = outcome.message_id.get(),
                source = outcome.source.as_str(),
                author_class = outcome.author_class.as_str(),
                outcome = outcome.status.as_str(),
                committed_steps = committed_steps.as_str(),
                pending_reaction = pending_reaction.as_str(),
                refusal_reason,
                persistence_error,
                "discord intake queue transaction finished with failed commit"
            );
        }
        _ => {
            tracing::info!(
                channel_id = outcome.channel_id.get(),
                message_id = outcome.message_id.get(),
                source = outcome.source.as_str(),
                author_class = outcome.author_class.as_str(),
                outcome = outcome.status.as_str(),
                committed_steps = committed_steps.as_str(),
                pending_reaction = pending_reaction.as_str(),
                refusal_reason,
                persistence_error,
                "discord intake queue transaction committed"
            );
        }
    }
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
            }
        }
    }

    #[async_trait]
    impl IntakeQueueCommitEffects for FakeEffects {
        async fn enqueue_soft_intervention(
            &mut self,
            _intervention: SoftInterventionSpec,
        ) -> MailboxEnqueueOutcome {
            self.enqueue_outcome.clone()
        }

        async fn apply_pending_reaction(
            &mut self,
            channel_id: serenity::ChannelId,
            message_id: serenity::MessageId,
            emoji: char,
        ) -> bool {
            self.reactions.push((channel_id, message_id, emoji));
            self.reaction_succeeds
        }

        async fn repair_queued_source_pending_reaction(
            &mut self,
            channel_id: serenity::ChannelId,
            message_id: serenity::MessageId,
            policy: IntakeQueuePendingReactionPolicy,
        ) -> Option<PendingReactionRepair> {
            let emoji = match policy {
                IntakeQueuePendingReactionPolicy::QueueState => self.repair_reaction?,
                IntakeQueuePendingReactionPolicy::Static(emoji) => emoji,
            };
            self.reactions.push((channel_id, message_id, emoji));
            Some(PendingReactionRepair {
                emoji,
                delivered: true,
            })
        }

        async fn notify_pending_reaction_failure(
            &mut self,
            channel_id: serenity::ChannelId,
            message_id: serenity::MessageId,
        ) {
            self.fallback_notices.push((channel_id, message_id));
        }

        fn advance_checkpoint(
            &mut self,
            channel_id: serenity::ChannelId,
            message_id: serenity::MessageId,
        ) -> u64 {
            self.checkpoints.push((channel_id, message_id));
            message_id.get()
        }

        async fn schedule_idle_kickoff(&mut self) -> usize {
            self.idle_kickoffs += 1;
            self.idle_kickoffs
        }
    }

    fn request(options: IntakeQueueCommitOptions) -> SoftInterventionCommitRequest {
        SoftInterventionCommitRequest {
            source: IntakeQueueCommitSource::BusyActiveTurn,
            author_class: IntakeQueueAuthorClass::Human,
            intervention: SoftInterventionSpec {
                channel_id: serenity::ChannelId::new(42),
                author_id: serenity::UserId::new(7),
                author_is_bot: false,
                author_is_allowed_automation: false,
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

    #[cfg(unix)]
    pub(in crate::services::discord::router) async fn committed_pending_ops(
        options: IntakeQueueCommitOptions,
    ) -> Vec<(char, bool)> {
        let mut effects = FakeEffects {
            enqueue_outcome: MailboxEnqueueOutcome {
                enqueued: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let outcome = commit_soft_intervention_transaction(&mut effects, request(options)).await;
        assert!(outcome.accepted());
        effects
            .reactions
            .into_iter()
            .map(|(_, _, emoji)| (emoji, true))
            .collect()
    }

    #[tokio::test]
    async fn accepted_commit_applies_reaction_and_advances_checkpoint() {
        use IntakeQueueCommittedStep::{
            CheckpointAdvanced, MailboxEnqueued, PendingReactionApplied,
        };
        use PendingReactionDecision::{Apply, Skip};
        use PendingReactionSkipReason::{Disabled, Failed};

        let queue = IntakeQueueCommitOptions::default();
        let fixed = IntakeQueueCommitOptions {
            pending_reaction: IntakeQueuePendingReactionPolicy::Static('🔄'),
            ..queue
        };
        let deferred = IntakeQueueCommitOptions {
            defer_pending_reaction: true,
            ..fixed
        };
        let channel = serenity::ChannelId::new(42);
        let message = serenity::MessageId::new(100);
        let queued = (channel, message, '📬');
        let custom = (channel, message, '🔄');

        for (options, merged, reaction_succeeds, reactions, decision) in [
            (queue, false, true, vec![queued], Apply('📬')),
            (queue, true, true, vec![queued], Apply('📬')),
            (fixed, false, true, vec![custom], Apply('🔄')),
            (deferred, false, true, vec![], Skip(Disabled)),
            (queue, false, false, vec![queued], Skip(Failed)),
            (fixed, true, false, vec![custom], Skip(Failed)),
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

            let steps = match decision {
                Apply(_) => vec![MailboxEnqueued, PendingReactionApplied, CheckpointAdvanced],
                Skip(_) => vec![MailboxEnqueued, CheckpointAdvanced],
            };
            let notices = if decision == Skip(Failed) {
                vec![(channel, message)]
            } else {
                vec![]
            };
            assert!(outcome.accepted());
            assert_eq!(outcome.merged(), merged);
            assert_eq!(outcome.pending_reaction, decision);
            assert_eq!(effects.reactions, reactions);
            assert_eq!(effects.fallback_notices, notices);
            assert_eq!(effects.checkpoints, [(channel, message)]);
            assert_eq!(outcome.checkpoint_advanced_to, Some(message.get()));
            assert_eq!(outcome.committed_steps, steps);
        }
    }

    #[tokio::test]
    async fn source_id_duplicate_refusal_repairs_existing_queue_reaction_without_checkpoint() {
        let mut effects = FakeEffects {
            enqueue_outcome: MailboxEnqueueOutcome {
                enqueued: false,
                merged: false,
                refusal_reason: Some(EnqueueRefusalReason::SourceIdAlreadyQueued),
                persistence_error: None,
                owner_pending: false,
            },
            repair_reaction: Some('📬'),
            ..FakeEffects::default()
        };

        let outcome =
            commit_soft_intervention_transaction(&mut effects, request(Default::default())).await;

        assert!(!outcome.accepted());
        assert_eq!(
            outcome.refusal_reason(),
            Some(EnqueueRefusalReason::SourceIdAlreadyQueued)
        );
        assert_eq!(
            outcome.pending_reaction,
            PendingReactionDecision::Apply('📬')
        );
        assert_eq!(
            effects.reactions,
            vec![(
                serenity::ChannelId::new(42),
                serenity::MessageId::new(100),
                '📬'
            )]
        );
        assert!(effects.checkpoints.is_empty());
        assert_eq!(
            outcome.committed_steps,
            vec![IntakeQueueCommittedStep::PendingReactionApplied]
        );
        assert!(
            effects.fallback_notices.is_empty(),
            "a delivered duplicate repair must not emit fallback UI"
        );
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
        assert_eq!(
            outcome.committed_steps,
            vec![IntakeQueueCommittedStep::MailboxEnqueued]
        );
    }
}
