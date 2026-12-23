use super::*;

/// Boxed inside a plain function so the turn's large future never sits in the intake frames above it.
pub(super) fn run<'a>(
    deps: &'a IntakeDeps<'_>,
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
    let (queued_at, queued) = match submission.origin {
        IntakeOrigin::QueuedDrain((at, route)) => (Some(at), route),
        _ => (None, None),
    };
    Box::pin(message_handler::finish_admitted_local(
        deps,
        submission.request,
        preserve_on_cancel,
        (queued_at, queued, submission.owner),
        submission.preloaded_uploads,
    ))
}
