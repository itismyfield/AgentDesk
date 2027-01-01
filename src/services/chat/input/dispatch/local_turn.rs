use super::*;
use crate::domain::ids::{ChannelId, MessageId};

pub(super) fn run<'a>(
    deps: &'a IntakeDeps<'_>,
    submission: IntakeSubmission,
) -> BoxedIntake<'a, super::super::IntakeExecution> {
    #[cfg(all(any(test, feature = "test-support"), unix))]
    if let Some(result) = super::boot_probe::final_local(&submission) {
        return Box::pin(async move {
            if matches!(&result, Ok(super::super::IntakeExecution::Executed))
                && let Some(owner) = submission.owner
            {
                owner.complete_locally().await;
            }
            result
        });
    }
    let (queued_at, queued) = match submission.origin {
        IntakeOrigin::QueuedDrain((at, route)) => (Some(at), route),
        _ => (None, None),
    };
    Box::pin(deps.finish_admitted_local(
        submission.request,
        (queued_at, queued, submission.owner),
        submission.preloaded_uploads,
    ))
}

pub async fn finish_admitted_local(
    deps: &IntakeDeps<'_>,
    permit: LocalAdmissionPermit,
    submission: IntakeSubmission,
) -> Result<super::super::IntakeExecution, crate::services::chat::Error> {
    use crate::services::chat::queue::input_owner::ingress::{self, IntakeSource};

    if !permit.permits_submission(&submission) {
        tracing::error!(
            admitted_channel_id = permit.channel_id.get(),
            submitted_channel_id = submission.request.channel_id.get(),
            admitted_request_owner = permit.request_owner.get(),
            submitted_request_owner = submission.request.request_owner.get(),
            "local admission permit does not match intake submission"
        );
        return Ok(super::super::IntakeExecution::ConsumedProtected);
    }
    let channel = submission.request.channel_id;
    if !ingress::takes_start(&submission.provider, channel.get())
        && !deps.shared.ready_for_input(channel, true).await
    {
        let Some(owner) = submission.owner else {
            return Err("provider_reset_pending".into());
        };
        owner.hold_before_submit("provider_reset_pending").await;
        return Ok(super::super::IntakeExecution::Deferred);
    }
    if !matches!(submission.origin, IntakeOrigin::QueuedDrain(_)) {
        received(
            deps.shared.pg_pool.as_ref(),
            permit.channel_id,
            submission.request.user_msg_id,
        )
        .await;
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
        use crate::services::turn_orchestrator::EnqueueRefusalReason;
        let loss = match &intake {
            ingress::Intake::Unpublished(reason) | ingress::Intake::Rejected(reason) => {
                Some(crate::services::chat::MailboxEnqueueOutcome {
                    persistence_error: Some(reason.clone()),
                    ..Default::default()
                })
            }
            ingress::Intake::Refused(EnqueueRefusalReason::RecoveryQueueFull) => {
                Some(crate::services::chat::MailboxEnqueueOutcome {
                    refusal_reason: Some(EnqueueRefusalReason::RecoveryQueueFull),
                    ..Default::default()
                })
            }
            _ => None,
        };
        if let Some(outcome) = loss {
            super::super::lost_notice::notify_if_lost(
                deps.shared,
                (
                    submission.request.channel_id,
                    submission.request.user_msg_id,
                ),
                &outcome,
                "owner_admission_unpublished",
            )
            .await;
        }
        return intake.live();
    }
    run(deps, submission).await
}

pub(in crate::services::chat) async fn received(
    pool: Option<&sqlx::PgPool>,
    channel: ChannelId,
    input: MessageId,
) {
    if let Some(pool) = pool
        && crate::domain::human_input::is_real_discord_message_id_value(input.get())
        && let Err(error) =
            crate::db::chat_cards::advance_answer(pool, channel.get(), input.created_at()).await
    {
        tracing::warn!(%channel,%error,"answer withdrawal failed");
    }
}
