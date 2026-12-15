use super::*;

/// Boxed inside a plain function so the turn's large future never sits in the intake frames above it.
pub(super) fn run<'a, 'b: 'a>(
    deps: &'a IntakeDeps<'b>,
    submission: IntakeSubmission,
    preserve_on_cancel: bool,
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
    let (queued_drain, queued) = match submission.origin {
        IntakeOrigin::QueuedDrain(route) => (true, route),
        _ => (false, None),
    };
    let discord_message = matches!(
        submission.origin,
        IntakeOrigin::LiveMessage | IntakeOrigin::RawAttachment
    )
    .then_some(submission.request.user_msg_id)
    .or_else(|| {
        (queued_drain
            && submission.provider == ProviderKind::Antigravity
            && preserve_on_cancel
            && crate::services::tui_input::input_key::is_discord_key(
                submission.request.user_msg_id.get(),
            ))
        .then_some(submission.request.user_msg_id)
    });
    Box::pin(message_handler::finish_admitted_local(
        deps,
        submission.request,
        preserve_on_cancel,
        (queued_drain, queued, submission.owner),
        submission.preloaded_uploads,
        discord_message,
    ))
}
