use super::{IntakeAdmission, IntakeBlockedReason, IntakeDeps, IntakeRoute, IntakeSubmission};
use crate::services::tui_o::cutover::{self, intake_route};

pub(crate) async fn admit_text_intake(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
) -> IntakeAdmission {
    let request = &submission.request;
    let channel = request.channel_id.get();
    if adk_runtime::services::remote_agent_mailbox::local_input_excluded(
        deps.shared.pg_pool.as_ref(),
        channel,
        request.user_msg_id.get(),
    )
    .await
    {
        return IntakeAdmission::WriterBlocked {
            reason: IntakeBlockedReason::RoutingDependencyFailed {
                detail: crate::config::remote_agents::LOCAL_BLOCKED.into(),
            },
        };
    }
    let routing = crate::logging::intake_stage::Span::start(request.user_msg_id.get(), "route");
    // Remote ownership leaves the Discord source unread even if local consent or replay could
    // otherwise take custody. The placement check below repeats this after asynchronous preflight.
    let decision =
        if let Some(remote) = intake_route::unread_writer(submission.provider.as_str(), channel) {
            leave_unread(channel, remote)
        } else {
            super::admission::admit_after_remote_check(deps, submission).await
        };
    routing.finish(match &decision {
        IntakeAdmission::Local(_) => "local",
        IntakeAdmission::Forwarded { .. } => "forwarded",
        IntakeAdmission::SkippedDuplicate => "duplicate",
        IntakeAdmission::ConsumedToHold => "existing_custody",
        IntakeAdmission::DeferredOpenRoute { .. } => "open_route",
        IntakeAdmission::DeferredWriterBoot(_) => "writer_boot_hold",
        IntakeAdmission::DeferredTurnMode(_) => "turn_mode_hold",
        IntakeAdmission::ReplayDeferred(_) => "replay_deferred",
        IntakeAdmission::Transient(..) => "transient",
        IntakeAdmission::WriterBlocked { .. } => "writer_blocked",
        IntakeAdmission::Blocked { .. } => "blocked",
    });
    decision
}

pub(super) async fn admit(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    channel_id: &str,
) -> Option<IntakeAdmission> {
    let provider = submission.provider.as_str();
    let channel = submission.request.channel_id.get();
    if intake_route::routed_home(provider, channel).is_some() {
        return None;
    }
    super::confirm_awaited_codex_turn(&submission.provider, channel).await;
    let observed = intake_route::observe_input_placement(provider, channel).await;
    if let Ok(route) = &observed
        && let Some(reason) = intake_route::transient_placement(provider, channel, route)
    {
        return Some(IntakeAdmission::Transient(reason, Vec::new()));
    }
    match observed {
        Err(_) if intake_route::routed_home(provider, channel).is_some() => None,
        Err(remote) => Some(leave_unread(channel, remote)),
        Ok(IntakeRoute::Hold(detail)) => {
            if cutover::codex_turn_awaited(channel).is_some() {
                return Some(IntakeAdmission::DeferredTurnMode(
                    super::turn_mode_uploads(deps, submission, channel_id).await,
                ));
            }
            if !intake_route::fresh_input_refused(&detail)
                && super::boot_custody::can_hold(provider, channel)
            {
                return Some(IntakeAdmission::DeferredWriterBoot(
                    super::turn_mode_uploads(deps, submission, channel_id).await,
                ));
            }
            Some(IntakeAdmission::WriterBlocked {
                reason: IntakeBlockedReason::RoutingDependencyFailed { detail },
            })
        }
        Ok(IntakeRoute::Unselected | IntakeRoute::Gateway) => None,
    }
}

fn leave_unread(channel: u64, remote: intake_route::RemoteWriter) -> IntakeAdmission {
    tracing::info!(%channel, owner = %remote.owner, "O input left unread for its remote writer");
    IntakeAdmission::WriterBlocked {
        reason: IntakeBlockedReason::RemoteOWriter {
            owner_instance_id: remote.owner,
        },
    }
}
