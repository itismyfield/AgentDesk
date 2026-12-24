use super::message_handler::{self, IntakeDeps, IntakeRequest};
use crate::db::intake_outbox_status::IntakeOutboxStatus;
use crate::services::cluster::intake_router_hook::{
    IntakeBlockedReason, IntakeRouterContext, IntakeRouterDecision, ResolvedSessionOwner,
    TransientIntake, try_route_intake,
};
use crate::services::cluster::intake_routing_config::OwnerAuthorityChannelOptIn;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;
use poise::serenity_prelude as serenity;

#[derive(Debug)]
pub(in crate::services::discord::router) struct QueuedTransitionBusyHandoff {
    pub(in crate::services::discord::router) held_channel: Option<serenity::ChannelId>,
    pub(in crate::services::discord::router) owned_uploads:
        crate::services::cluster::attachment_transfer::uploads::PendingUploads,
}
impl std::fmt::Display for QueuedTransitionBusyHandoff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("queued intake transition busy")
    }
}
impl std::error::Error for QueuedTransitionBusyHandoff {}

use crate::services::cluster::intake_router_hook::owner_record::custody as routed;

mod admission;
pub(in crate::services::discord::router) use admission::turn_mode_uploads;
pub(crate) use writer_hold::admit_text_intake;
mod attachment;
pub(in crate::services::discord::router) mod boot_custody;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) mod boot_probe;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use boot_custody::abort_transient_watch_for_test;
mod custody_notice_delay;
mod local_turn;
mod notice;
mod policy_channel;
mod queued;
tokio::task_local! {
    pub(super) static QUEUED_START_ORIGINS: Vec<String>;
}
mod writer_hold;
#[cfg(any(test, feature = "test-support"))]
pub(super) use upload_take::after_upload_take;
pub(crate) mod replay_admission;
mod skill;
#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "test-support"))]
mod upload_take;

pub(in crate::services::discord) use attachment::prepare_catch_up_uploads;
pub(crate) use attachment::resolve_attachment_admission;
pub(in crate::services::discord::router) use attachment::{
    prepare_admitted_live_attachments, restore_thread_session,
};
pub(in crate::services::discord) use boot_custody::{watch_notice_sources, writer_boot_held};
use notice::notify_blocked_intake;
#[cfg(unix)]
pub(in crate::services::discord) use queued::fail_writer_front;
pub(in crate::services::discord::router) use queued::hand_back_race_lost;
pub(crate) use queued::{
    QueuedAdmissionDisposition, admit_queued_intake, finish_admitted_queued_intake,
    start_owner_front,
};
pub(crate) use skill::dispatch_skill_intake;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntakeOrigin {
    LiveMessage,
    /// A queue item, carrying the route it resolved before it was queued.
    QueuedDrain(
        (
            std::time::Instant,
            Option<crate::services::turn_orchestrator::QueuedRoute>,
        ),
    ),
    SlashSkill,
    RawAttachment,
}

impl IntakeOrigin {
    fn should_notify_blocked(self, reason: &IntakeBlockedReason) -> bool {
        reason.is_final()
            || !matches!(self, Self::QueuedDrain(_))
                && !matches!(
                    reason,
                    IntakeBlockedReason::Transient(_) | IntakeBlockedReason::RemoteOWriter { .. }
                )
    }
}

pub(crate) struct IntakeSubmission {
    pub(crate) provider: ProviderKind,
    pub(crate) request: IntakeRequest,
    pub(crate) origin: IntakeOrigin,
    pub(crate) has_nonportable_uploads: bool,
    pub(in crate::services::discord::router) attachments:
        Vec<message_handler::AttachmentDescriptor>,
    pub(crate) preloaded_uploads:
        crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    /// The owner's claimed front this queued start runs; such a start is never admitted again.
    pub(in crate::services::discord) owner: Option<message_handler::OwnerTurn>,
}

#[derive(Debug)]
pub(crate) struct LocalAdmissionPermit {
    channel_id: serenity::ChannelId,
    request_owner: serenity::UserId,
    prepared_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
}

impl LocalAdmissionPermit {
    fn for_submission(submission: &IntakeSubmission) -> Self {
        Self {
            channel_id: submission.request.channel_id,
            request_owner: submission.request.request_owner,
            prepared_uploads: Vec::new(),
        }
    }

    fn permits_submission(&self, submission: &IntakeSubmission) -> bool {
        self.channel_id == submission.request.channel_id
            && self.request_owner == submission.request.request_owner
    }
}

#[derive(Debug)]
pub(crate) enum IntakeAdmission {
    Local(LocalAdmissionPermit),
    /// A local gateway retains an input while its execution writer is held.
    DeferredWriterBoot(
        String,
        Result<crate::services::cluster::attachment_transfer::uploads::PendingUploads, String>,
    ),
    Transient(
        TransientIntake,
        crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    ),
    /// An O Hold without local custody authority; it never settles a live checkpoint.
    WriterBlocked {
        cause: &'static str,
        reason: IntakeBlockedReason,
    },
    Forwarded {
        target_instance_id: String,
        outbox_id: i64,
    },
    SkippedDuplicate,
    ConsumedToHold,
    /// The replay check could not decide; the input waits in durable custody instead of starting.
    ReplayDeferred(replay_admission::ReplayDefer),
    DeferredOpenRoute {
        target_instance_id: String,
        prepared_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    },
    Blocked {
        reason: IntakeBlockedReason,
        prepared_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    },
}

/// Common convenience path for producers that do not already own a durable
/// queued Intervention. Queue drains call `admit_text_intake` first so they can
/// preserve the original item before any marker/card teardown.
pub(crate) async fn dispatch_text_intake(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
) -> Result<SourceDisposition, super::super::Error> {
    let admission = admit_text_intake(deps, &submission).await;
    finish_admission(deps, admission, submission).await
}

pub(crate) fn live_checkpoint_waits(
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> bool {
    *provider == ProviderKind::Codex
        && crate::services::tui_o::cutover::turn_selected(channel_id.get())
}

/// Advances the checkpoint before any effect, except that a deferred input advances it only once
/// the queue holds it. Boxed so the caller's frame stays the size of a plain dispatch.
pub(crate) fn dispatch_live_text_intake<'a>(
    deps: &'a IntakeDeps<'_>,
    submission: IntakeSubmission,
    checkpoint: Box<dyn FnOnce() + Send + 'a>,
) -> BoxedIntake<'a> {
    Box::pin(async move {
        let admission = admit_text_intake(deps, &submission).await;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        boot_probe::after_preflight(&submission).await;
        let waits = admission_waits_for_custody(&admission);
        // An owner admission moves the checkpoint only once it is Accepted.
        let waits = waits
            || super::super::queue_io::input_owner::ingress::adopt(
                deps.shared,
                &submission.provider,
                submission.request.channel_id,
            )
            .await
                != Ok(false);
        if !waits {
            checkpoint();
            Box::pin(finish_admission(deps, admission, submission)).await?;
            return Ok(());
        }
        finish_deferred(deps, admission, submission, checkpoint).await
    })
}

/// The gate's O-only pre-checkpoint path: only the new Hold outcomes defer its checkpoint.
/// Other admissions keep that gate's existing pre-effect checkpoint policy.
pub(crate) fn dispatch_o_hold_intake<'a>(
    deps: &'a IntakeDeps<'_>,
    submission: IntakeSubmission,
    checkpoint: Box<dyn FnOnce() + Send + 'a>,
) -> BoxedIntake<'a> {
    Box::pin(async move {
        let admission = admit_text_intake(deps, &submission).await;
        if matches!(
            &admission,
            IntakeAdmission::DeferredWriterBoot(..)
                | IntakeAdmission::Transient(..)
                | IntakeAdmission::WriterBlocked { .. }
        ) {
            finish_deferred(deps, admission, submission, checkpoint).await
        } else {
            checkpoint();
            finish_admission(deps, admission, submission).await?;
            Ok(())
        }
    })
}

/// An attachment the gateway did not admit locally. Only a turn-mode deferral moves the checkpoint,
/// once the queue holds it; every other outcome leaves the checkpoint where it was.
pub(crate) async fn finish_nonlocal_attachment_admission(
    deps: &IntakeDeps<'_>,
    admission: IntakeAdmission,
    submission: IntakeSubmission,
) -> Result<(), super::super::Error> {
    attachment::mark_forwarded_recv(&admission, &submission);
    let waits = matches!(
        admission,
        IntakeAdmission::DeferredWriterBoot(..)
            | IntakeAdmission::Transient(..)
            | IntakeAdmission::WriterBlocked { .. }
    );
    if !waits {
        finish_admission(deps, admission, submission).await?;
        return Ok(());
    }
    let (provider, request) = (submission.provider.clone(), &submission.request);
    let (channel_id, message_id) = (request.channel_id, request.user_msg_id);
    let checkpoint = move || {
        super::super::advance_last_message_checkpoint(
            deps.shared,
            &provider,
            channel_id,
            message_id,
        );
    };
    finish_deferred(deps, admission, submission, checkpoint).await
}

fn admission_waits_for_custody(admission: &IntakeAdmission) -> bool {
    matches!(
        admission,
        IntakeAdmission::ReplayDeferred(_)
            | IntakeAdmission::DeferredWriterBoot(..)
            | IntakeAdmission::Transient(..)
            | IntakeAdmission::WriterBlocked { .. }
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceDisposition {
    Checkpoint,
    LeaveUnread,
}

/// A deferred input advances its checkpoint only after the queue durably holds it.
async fn finish_deferred(
    deps: &IntakeDeps<'_>,
    admission: IntakeAdmission,
    submission: IntakeSubmission,
    checkpoint: impl FnOnce(),
) -> Result<(), super::super::Error> {
    let disposition = Box::pin(finish_admission(deps, admission, submission)).await?;
    if disposition == SourceDisposition::Checkpoint {
        checkpoint();
    }
    Ok(())
}

async fn finish_admission(
    deps: &IntakeDeps<'_>,
    admission: IntakeAdmission,
    mut submission: IntakeSubmission,
) -> Result<SourceDisposition, super::super::Error> {
    match admission {
        IntakeAdmission::Transient(reason, prepared_uploads) => {
            if !prepared_uploads.is_empty() {
                submission.preloaded_uploads.extend(prepared_uploads);
                submission.attachments.clear();
            }
            return boot_custody::retain_transient(deps, submission, reason).await;
        }
        IntakeAdmission::DeferredWriterBoot(_, prepared) => {
            return boot_custody::retain(deps, submission, prepared).await;
        }
        IntakeAdmission::WriterBlocked { cause, ref reason } => {
            notify_blocked_intake(deps, &submission, reason, Some(cause)).await;
            return Ok(SourceDisposition::LeaveUnread);
        }
        IntakeAdmission::Local(permit) => {
            finish_admitted_local(deps, permit, submission).await?;
        }
        IntakeAdmission::DeferredOpenRoute {
            prepared_uploads, ..
        } => {
            submission.preloaded_uploads.extend(prepared_uploads);
            hold_in_queue(deps, submission, "open_route_deferred").await?;
        }
        IntakeAdmission::ReplayDeferred(defer) => {
            if defer == replay_admission::ReplayDefer::LookupFailed {
                let reason = IntakeBlockedReason::RoutingDependencyFailed {
                    detail: "기존 실행 여부를 확인하지 못해 새 실행을 보류했습니다.".into(),
                };
                notify_blocked_intake(deps, &submission, &reason, None).await;
            }
            let why = format!("replay check deferred ({defer:?})");
            hold_in_custody(deps, submission, why).await?;
        }
        IntakeAdmission::Blocked {
            reason,
            prepared_uploads,
        } if submission.origin.should_notify_blocked(&reason) => {
            submission.preloaded_uploads.extend(prepared_uploads);
            return Box::pin(settle_blocked(deps, submission, reason)).await;
        }
        IntakeAdmission::Forwarded { .. }
        | IntakeAdmission::SkippedDuplicate
        | IntakeAdmission::ConsumedToHold
        | IntakeAdmission::Blocked { .. } => {}
    }
    Ok(SourceDisposition::Checkpoint)
}

async fn refuse_recovered_attachments(
    http: &serenity::Http,
    provider: &ProviderKind,
    message: &serenity::Message,
    detail: String,
) -> bool {
    let input = notice::BlockedInput {
        provider: provider.clone(),
        channel: message.channel_id,
        message: message.id,
        sources: Vec::new(),
    };
    let reason = IntakeBlockedReason::AttachmentUnavailable { detail };
    notice::refuse_input(http, &input, &reason).await
}

async fn hold_in_queue(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    site: &'static str,
) -> Result<super::enqueue_loss::EnqueueVerdict, super::super::Error> {
    use super::enqueue_loss::{EnqueueVerdict, notify_if_lost};
    let ids = (
        submission.request.channel_id,
        submission.request.user_msg_id,
    );
    let Some(outcome) = enqueue_live_submission(deps, submission, false, None).await else {
        return Ok(EnqueueVerdict::Retained);
    };
    let verdict = notify_if_lost(deps.http, deps.shared, ids, &outcome, site).await;
    if verdict == EnqueueVerdict::Pending {
        return Err(format!("{site} input {} awaits owner admission", ids.1).into());
    }
    Ok(verdict)
}

async fn settle_blocked(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    reason: IntakeBlockedReason,
) -> Result<SourceDisposition, super::super::Error> {
    let input = notice::BlockedInput::from(&submission);
    let unprepared = !submission.attachments.is_empty() && submission.preloaded_uploads.is_empty();
    let recovered_later = deps.shared.pg_pool.is_some()
        && intake_route::recovers_attachments(submission.request.channel_id.get());
    if reason.is_final() || (unprepared && !recovered_later) {
        return Ok(
            match notice::refuse_input(deps.http, &input, &reason).await {
                true => SourceDisposition::Checkpoint,
                false => SourceDisposition::LeaveUnread,
            },
        );
    }
    if !unprepared
        && hold_in_queue(deps, submission, "blocked_deferred").await?
            == super::enqueue_loss::EnqueueVerdict::Lost
    {
        return Ok(SourceDisposition::LeaveUnread);
    }
    notice::notify_waiting_input(deps.http, &input, &reason, None).await;
    Ok(match unprepared {
        true => SourceDisposition::LeaveUnread,
        false => SourceDisposition::Checkpoint,
    })
}

pub(crate) async fn finish_admitted_text_intake(
    deps: &IntakeDeps<'_>,
    permit: LocalAdmissionPermit,
    submission: IntakeSubmission,
) -> Result<(), super::super::Error> {
    finish_admitted_local(deps, permit, submission)
        .await
        .map(|_| ())
}

pub(crate) async fn finish_admitted_local(
    deps: &IntakeDeps<'_>,
    permit: LocalAdmissionPermit,
    submission: IntakeSubmission,
) -> Result<super::IntakeExecution, super::super::Error> {
    use super::super::queue_io::input_owner::ingress::{self, IntakeSource};

    if !permit.permits_submission(&submission) {
        tracing::error!(
            admitted_channel_id = permit.channel_id.get(),
            submitted_channel_id = submission.request.channel_id.get(),
            admitted_request_owner = permit.request_owner.get(),
            submitted_request_owner = submission.request.request_owner.get(),
            "local admission permit does not match intake submission"
        );
        return Ok(super::IntakeExecution::ConsumedProtected);
    }
    let source = match submission.origin {
        IntakeOrigin::QueuedDrain(_) => IntakeSource::QueuedDrain,
        _ => IntakeSource::Live,
    };
    if submission.owner.is_none()
        && let Some(intake) = ingress::intake(
            deps.shared,
            &submission.provider,
            &submission.request,
            submission.preloaded_uploads.clone(),
            source,
        )
        .await
    {
        return intake.live();
    }
    local_turn::run(deps, submission).await
}

type BoxedIntake<'a, T = ()> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<T, super::super::Error>> + Send + 'a>,
>;

/// Queues a deferred input with every absorbed source; an Err leaves its checkpoint unread.
async fn hold_in_custody(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    why: String,
) -> Result<(), super::super::Error> {
    let channel_id = submission.request.channel_id.get();
    // Unprepared Discord attachments cannot ride the queue item; refuse rather than keep text only.
    let unprepared = !submission.attachments.is_empty();
    if unprepared || !defer_with_all_sources(deps, submission).await {
        return Err(format!("{why}; channel {channel_id} refused custody").into());
    }
    Ok(())
}

/// Boxed inside a plain function: a second inline enqueue future would grow the caller's stack frame.
fn defer_with_all_sources<'a>(
    deps: &'a IntakeDeps<'_>,
    submission: IntakeSubmission,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
    Box::pin(defer_live_submission(deps, submission, true))
}

/// Queues a live input behind the slow backstop, with every absorbed source when asked; true once
/// the queue durably holds it.
pub(in crate::services::discord::router) async fn defer_live_submission(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    all_sources: bool,
) -> bool {
    enqueue_live_submission(deps, submission, all_sources, None)
        .await
        .as_ref()
        .is_none_or(live_enqueue_committed)
}

fn live_enqueue_committed(outcome: &super::super::MailboxEnqueueOutcome) -> bool {
    let duplicate = matches!(
        outcome.refusal_reason,
        Some(
            crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued
                | crate::services::turn_orchestrator::EnqueueRefusalReason::LastItemDedup
        )
    );
    (outcome.enqueued || outcome.merged || duplicate) && outcome.persistence_error.is_none()
}

/// The live enqueue behind [`defer_live_submission`]; `None` for a queued drain the queue holds.
async fn enqueue_live_submission(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    all_sources: bool,
    custody: Option<super::super::queue_io::EnqueueCustody>,
) -> Option<super::super::MailboxEnqueueOutcome> {
    if matches!(submission.origin, IntakeOrigin::QueuedDrain(_)) {
        return None;
    }
    let request = submission.request;
    let channel_id = request.channel_id;
    let mut intervention = super::response_format::build_race_requeued_intervention(
        request.request_owner,
        request.user_msg_id,
        &request.user_text,
        request.preserve_on_cancel,
        request.reply_context,
        request.has_reply_boundary,
        request.merge_consecutive,
        submission.preloaded_uploads,
    );
    let absorbed = request.source_message_ids.iter().copied();
    for source in absorbed.filter(|&source| all_sources && source != request.user_msg_id) {
        let generation = intervention.queued_generation;
        let queued = match request.preserve_on_cancel {
            true => {
                crate::services::turn_orchestrator::SourceMessageQueuedGeneration::user_instruction(
                    source, generation,
                )
            }
            false => crate::services::turn_orchestrator::SourceMessageQueuedGeneration::new(
                source, generation,
            ),
        };
        intervention.source_message_ids.push(source);
        intervention.source_message_queued_generations.push(queued);
    }
    let verified_single = request.prompt_origin.verified_human()
        && (request.source_message_ids.is_empty()
            || request.source_message_ids.as_slice() == [request.user_msg_id]);
    let intervention = intervention.with_verified_human_origin(verified_single);
    let outcome = super::super::queue_io::with_post_enqueue_idle_queue_kick_suppressed(
        super::super::queue_io::mailbox_enqueue_live_intervention(
            deps.shared,
            &submission.provider,
            channel_id,
            intervention,
            custody,
        ),
    )
    .await;
    // The in-memory enqueue may still have succeeded when durable persistence
    // reports an error. Always arm the lost-wakeup net when backlog exists.
    super::super::arm_slow_idle_queue_backstop_if_queue_nonempty(
        deps.shared,
        &submission.provider,
        channel_id,
        "intake_open_route_deferred",
    )
    .await;
    Some(outcome)
}
