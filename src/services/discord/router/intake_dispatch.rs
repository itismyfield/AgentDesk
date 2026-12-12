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
mod boot_custody;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use boot_custody::abort_transient_watch_for_test;
#[cfg(test)]
mod initial_fresh_tests;
mod local_turn;
mod notice;
mod policy_channel;
mod queued;
mod writer_hold;
#[cfg(any(test, feature = "test-support"))]
pub(super) use upload_take::after_upload_take;
pub(crate) mod replay_admission;
#[cfg(test)]
mod replay_admission_tests;
mod skill;
#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "test-support"))]
mod upload_take;

pub(in crate::services::discord) use crate::services::discord::queue_io::input_owner::ingress::TRANSIENT_HELD;
pub(in crate::services::discord::router) use attachment::prepare_admitted_live_attachments;
pub(in crate::services::discord) use attachment::prepare_catch_up_uploads;
pub(crate) use attachment::resolve_attachment_admission;
pub(in crate::services::discord) use boot_custody::{
    WRITER_HELD, watch_notice_sources, writer_boot_held,
};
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
    QueuedDrain(Option<crate::services::turn_orchestrator::QueuedRoute>),
    SlashSkill,
    RawAttachment,
}

impl IntakeOrigin {
    fn should_notify_blocked(self, reason: &IntakeBlockedReason) -> bool {
        !matches!(self, Self::QueuedDrain(_))
            || matches!(
                reason,
                IntakeBlockedReason::NonPortableAttachmentForeignOwner { .. }
                    | IntakeBlockedReason::NonPortableAttachmentRoutedTarget { .. }
                    | IntakeBlockedReason::AttachmentUnavailable { .. }
            )
    }
}

pub(crate) struct IntakeSubmission {
    pub(crate) provider: ProviderKind,
    pub(crate) request: IntakeRequest,
    pub(crate) origin: IntakeOrigin,
    pub(crate) preserve_on_cancel: bool,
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
    #[cfg(unix)]
    ConsentHeld(
        Box<
            Result<super::herdr_consent::admission::Hold, super::herdr_consent::admission::Refusal>,
        >,
    ),
    Local(LocalAdmissionPermit),
    /// A local gateway retains an input while its execution writer is held.
    DeferredWriterBoot(
        Result<crate::services::cluster::attachment_transfer::uploads::PendingUploads, String>,
    ),
    Transient(TransientIntake),
    /// An O Hold without local custody authority; it never settles a live checkpoint.
    WriterBlocked {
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
    },
    /// A Codex takeover turn still runs on Legacy; the input waits queued for turn mode, with its
    /// attachments made portable or the reason they could not be.
    DeferredTurnMode(
        Result<crate::services::cluster::attachment_transfer::uploads::PendingUploads, String>,
    ),
}

#[cfg(all(any(test, feature = "test-support"), unix))]
impl IntakeAdmission {
    pub(in crate::services::discord) fn is_local_for_tests(&self) -> bool {
        matches!(self, Self::Local(_))
    }
}

/// Common convenience path for producers that do not already own a durable
/// queued Intervention. Queue drains call `admit_text_intake` first so they can
/// preserve the original item before any marker/card teardown.
pub(crate) async fn dispatch_text_intake(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
) -> Result<(), super::super::Error> {
    let admission = admit_text_intake(deps, &submission).await;
    finish_text_intake_admission(deps, admission, submission).await
}

/// Channel opt-in retains source projection; final execution still needs its supported scope.
pub(crate) fn checkpoint_waits_for_admission(channel_id: serenity::ChannelId) -> bool {
    #[cfg(unix)]
    if super::herdr_consent::endpoint(channel_id.get()).is_some() {
        return true;
    }
    replay_admission::dormant_start(&channel_id.get().to_string()).is_none()
}

/// A turn-selected Codex channel may queue a live input for turn mode, so its checkpoint waits too.
pub(crate) fn live_checkpoint_waits(
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> bool {
    checkpoint_waits_for_admission(channel_id)
        || (*provider == ProviderKind::Codex
            && crate::services::tui_o::cutover::turn_selected(channel_id.get()))
}

/// Advances the checkpoint before any effect, except that a deferred input advances it only once
/// the queue holds it. Boxed so the caller's frame stays the size of a plain dispatch.
pub(crate) fn dispatch_live_text_intake<'a, 'b: 'a>(
    deps: &'a IntakeDeps<'b>,
    submission: IntakeSubmission,
    checkpoint: impl FnOnce() + Send + 'a,
) -> BoxedIntake<'a> {
    Box::pin(async move {
        let admission = admit_text_intake(deps, &submission).await;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        super::herdr_consent::admission::hooks::after_preflight(&submission).await;
        let waits = admission_waits_for_custody(&admission);
        #[cfg(unix)]
        let waits =
            waits || super::herdr_consent::endpoint(submission.request.channel_id.get()).is_some();
        // An owner admission moves the checkpoint only once it is Accepted.
        let waits = waits
            || super::super::queue_io::input_ingress::adopt(
                deps.shared,
                &submission.provider,
                submission.request.channel_id,
            )
            .await
                != Ok(false);
        if !waits {
            checkpoint();
            return finish_text_intake_admission(deps, admission, submission).await;
        }
        finish_deferred(deps, admission, submission, checkpoint).await
    })
}

/// The gate's O-only pre-checkpoint path: only the new Hold outcomes defer its checkpoint.
/// Other admissions keep that gate's existing pre-effect checkpoint policy.
pub(crate) fn dispatch_o_hold_intake<'a, 'b: 'a>(
    deps: &'a IntakeDeps<'b>,
    submission: IntakeSubmission,
    checkpoint: impl FnOnce() + Send + 'a,
) -> BoxedIntake<'a> {
    Box::pin(async move {
        let admission = admit_text_intake(deps, &submission).await;
        if matches!(
            &admission,
            IntakeAdmission::DeferredWriterBoot(_)
                | IntakeAdmission::Transient(_)
                | IntakeAdmission::WriterBlocked { .. }
        ) {
            finish_deferred(deps, admission, submission, checkpoint).await
        } else {
            checkpoint();
            finish_text_intake_admission(deps, admission, submission).await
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
        IntakeAdmission::DeferredTurnMode(_)
            | IntakeAdmission::DeferredWriterBoot(_)
            | IntakeAdmission::Transient(_)
            | IntakeAdmission::WriterBlocked { .. }
    );
    #[cfg(unix)]
    let waits = waits || matches!(admission, IntakeAdmission::ConsentHeld(_));
    if !waits {
        return finish_text_intake_admission(deps, admission, submission).await;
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
    #[cfg(unix)]
    if matches!(admission, IntakeAdmission::ConsentHeld(_)) {
        return true;
    }
    matches!(
        admission,
        IntakeAdmission::ReplayDeferred(_)
            | IntakeAdmission::DeferredTurnMode(_)
            | IntakeAdmission::DeferredWriterBoot(_)
            | IntakeAdmission::Transient(_)
            | IntakeAdmission::WriterBlocked { .. }
    )
}

/// A deferred input advances its checkpoint only after the queue durably holds it.
async fn finish_deferred(
    deps: &IntakeDeps<'_>,
    admission: IntakeAdmission,
    submission: IntakeSubmission,
    checkpoint: impl FnOnce(),
) -> Result<(), super::super::Error> {
    let refused = matches!(&admission, IntakeAdmission::WriterBlocked { .. });
    finish_text_intake_admission(deps, admission, submission).await?;
    if !refused {
        checkpoint();
    }
    Ok(())
}

pub(crate) async fn finish_text_intake_admission(
    deps: &IntakeDeps<'_>,
    admission: IntakeAdmission,
    mut submission: IntakeSubmission,
) -> Result<(), super::super::Error> {
    match admission {
        IntakeAdmission::Transient(reason) => {
            boot_custody::retain_transient(deps, submission, reason).await?
        }
        IntakeAdmission::DeferredWriterBoot(prepared) => {
            boot_custody::retain(deps, submission, prepared).await?;
        }
        IntakeAdmission::WriterBlocked { ref reason } => {
            notify_blocked_intake(deps, &submission, reason).await;
        }
        #[cfg(unix)]
        IntakeAdmission::ConsentHeld(hold) => {
            super::herdr_consent::admission::hold_live(deps, submission, *hold).await?;
        }
        IntakeAdmission::Local(permit) => {
            finish_admitted_local(deps, permit, submission).await?;
        }
        IntakeAdmission::DeferredOpenRoute {
            prepared_uploads, ..
        } => {
            submission.preloaded_uploads.extend(prepared_uploads);
            let request = &submission.request;
            let ids = (request.channel_id, request.user_msg_id);
            if let Some(outcome) = enqueue_live_submission(deps, submission, false).await {
                let site = "open_route_deferred";
                let (http, shared) = (deps.http, deps.shared);
                let verdict =
                    super::enqueue_loss::notify_if_lost(http, shared, ids, &outcome, site);
                // A pending owner admission is not done: an Err keeps the checkpoint unread.
                if verdict.await == super::enqueue_loss::EnqueueVerdict::Pending {
                    return Err(format!("open-route input {} awaits owner admission", ids.1).into());
                }
            }
        }
        IntakeAdmission::DeferredTurnMode(prepared) => {
            let why = match prepared {
                Ok(uploads) => {
                    submission.preloaded_uploads.extend(uploads);
                    submission.attachments.clear();
                    "Codex turn mode is awaited".to_string()
                }
                Err(detail) => format!("Codex turn mode is awaited; attachments: {detail}"),
            };
            hold_in_custody(deps, submission, why).await?;
        }
        IntakeAdmission::ReplayDeferred(defer) => {
            if defer == replay_admission::ReplayDefer::LookupFailed {
                let reason = IntakeBlockedReason::RoutingDependencyFailed {
                    detail: "기존 실행 여부를 확인하지 못해 새 실행을 보류했습니다. 완료 여부를 확인한 뒤 다시 시도해 주세요."
                        .into(),
                };
                notify_blocked_intake(deps, &submission, &reason).await;
            }
            let why = format!("replay check deferred ({defer:?})");
            hold_in_custody(deps, submission, why).await?;
        }
        IntakeAdmission::Blocked { ref reason }
            if submission.origin.should_notify_blocked(reason) =>
        {
            notify_blocked_intake(deps, &submission, reason).await;
        }
        IntakeAdmission::Forwarded { .. }
        | IntakeAdmission::SkippedDuplicate
        | IntakeAdmission::ConsumedToHold
        | IntakeAdmission::Blocked { .. } => {}
    }
    Ok(())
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
    use super::super::queue_io::input_ingress::{self, IntakeSource};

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
    #[cfg(unix)]
    if let Some(hold) =
        super::herdr_consent::admission::check(deps, &submission.provider, &submission.request)
            .await
    {
        if matches!(submission.origin, IntakeOrigin::QueuedDrain(_)) {
            return Err(Box::new(super::herdr_consent::admission::QueuedHold(hold)));
        }
        super::herdr_consent::admission::hold_live(deps, submission, hold).await?;
        return Ok(super::IntakeExecution::Deferred);
    }
    let preserve_on_cancel = submission.preserve_on_cancel;
    let source = match submission.origin {
        IntakeOrigin::QueuedDrain(_) => IntakeSource::QueuedDrain,
        _ => IntakeSource::Live,
    };
    if submission.owner.is_none()
        && let Some(intake) = input_ingress::intake(
            deps.shared,
            &submission.provider,
            &submission.request,
            submission.preloaded_uploads.clone(),
            source,
            !submission.attachments.is_empty(),
        )
        .await
    {
        return intake.live();
    }
    local_turn::run(deps, submission, preserve_on_cancel).await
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
fn defer_with_all_sources<'a, 'b: 'a>(
    deps: &'a IntakeDeps<'b>,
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
    enqueue_live_submission(deps, submission, all_sources)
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
        submission.preserve_on_cancel,
        request.reply_context,
        request.has_reply_boundary,
        request.merge_consecutive,
        submission.preloaded_uploads,
    );
    let absorbed = request.source_message_ids.iter().copied();
    for source in absorbed.filter(|&source| all_sources && source != request.user_msg_id) {
        let generation = intervention.queued_generation;
        let queued = match submission.preserve_on_cancel {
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
    #[cfg(unix)]
    if super::herdr_consent::endpoint(channel_id.get()).is_some() {
        let origin = format!("{:?}", submission.origin);
        for source in &mut intervention.source_message_queued_generations {
            source.origin = Some(origin.clone());
        }
    }
    let outcome = super::super::queue_io::with_post_enqueue_idle_queue_kick_suppressed(
        super::super::mailbox_enqueue_intervention(
            deps.shared,
            &submission.provider,
            channel_id,
            intervention,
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

/// A turn-mode wait whose Legacy turn ended unseen here (a restart or a clear took its completion)
/// confirms by the check boot and completion run; an unfinished Legacy turn keeps it waiting.
async fn confirm_awaited_codex_turn(provider: &ProviderKind, channel: u64) {
    use super::super::tui_direct_pending_start::turn_retirement::codex;
    let turn = crate::services::tui_o::cutover::codex_turn_awaited(channel);
    let Some(turn) = turn.filter(|_| *provider == ProviderKind::Codex) else {
        return;
    };
    match tokio::task::spawn_blocking(move || codex::confirm_current(channel, &turn)).await {
        Ok(codex::Confirmation::Confirmed) => {
            super::super::turn_presence::supervisor::register(provider, &[channel]);
        }
        Ok(codex::Confirmation::Retry(detail)) => {
            tracing::info!(
                channel,
                detail,
                "[tui_o] Codex turn mode waits; input stays queued"
            );
        }
        Ok(codex::Confirmation::Unselected) | Err(_) => {}
    }
}

/// An owner front refused only because Codex turn mode is still awaited.
pub(crate) const TURN_MODE_AWAITED: &str =
    "NotSent(\"owner_front_not_admitted: turn_mode_awaited\")";

/// The held-front read for an awaited turn mode: the confirmation check boot and completion run,
/// so the first look after Legacy's turn is gone confirms and wakes the owner once.
#[cfg(unix)]
pub(crate) fn turn_mode_watch(
    channel: u64,
) -> Option<crate::services::discord::queue_io::input_owner::held_watch::ScreenProbe> {
    use super::super::tui_direct_pending_start::turn_retirement::codex;
    use crate::services::claude_tui::busy_inject::Screen;
    let turn = crate::services::tui_o::cutover::codex_turn_awaited(channel)?;
    Some(Box::new(move || {
        match codex::confirm_current(channel, &turn) {
            codex::Confirmation::Confirmed => {
                super::super::turn_presence::supervisor::register(&ProviderKind::Codex, &[channel]);
                Screen::Ready
            }
            codex::Confirmation::Unselected => Screen::Ready,
            codex::Confirmation::Retry(_) => Screen::Unknown,
        }
    }))
}

fn log_nonlocal_admission(admission: &IntakeAdmission, channel_id: &str, user_msg_id: &str) {
    match admission {
        #[cfg(unix)]
        IntakeAdmission::ConsentHeld(_) => {
            tracing::info!(channel_id, user_msg_id, "consent keeps original custody")
        }
        IntakeAdmission::Forwarded {
            target_instance_id,
            outbox_id,
        } => tracing::info!(
            %target_instance_id,
            outbox_id,
            channel_id,
            user_msg_id,
            "[intake_dispatch] forwarded; local execution fenced"
        ),
        IntakeAdmission::ReplayDeferred(defer) => tracing::warn!(
            ?defer,
            channel_id,
            user_msg_id,
            "[intake_dispatch] replay check deferred; local execution fenced"
        ),
        IntakeAdmission::SkippedDuplicate | IntakeAdmission::ConsumedToHold => tracing::info!(
            channel_id,
            user_msg_id,
            "[intake_dispatch] duplicate skipped; local execution fenced"
        ),
        IntakeAdmission::DeferredOpenRoute {
            target_instance_id, ..
        } => tracing::info!(
            %target_instance_id,
            channel_id,
            user_msg_id,
            "[intake_dispatch] distinct open route deferred; local execution fenced"
        ),
        IntakeAdmission::Blocked { reason } | IntakeAdmission::WriterBlocked { reason } => {
            tracing::warn!(
                ?reason,
                channel_id,
                user_msg_id,
                "[intake_dispatch] unsafe placement blocked; local execution fenced"
            )
        }
        IntakeAdmission::DeferredWriterBoot(_) => tracing::info!(
            channel_id,
            user_msg_id,
            "[intake_dispatch] queued until writer readiness"
        ),
        IntakeAdmission::DeferredTurnMode(_) => tracing::info!(
            channel_id,
            user_msg_id,
            "[intake_dispatch] queued until Codex turn mode is confirmed"
        ),
        IntakeAdmission::Local(_) | IntakeAdmission::Transient(_) => {}
    }
}
