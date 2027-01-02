use super::TransientIntake;
use super::{IntakeAdmission, IntakeBlockedReason, IntakeDeps, IntakeRoute, IntakeSubmission};
use crate::services::tui_o::ownership::execution;
use crate::services::tui_o::{cutover, cutover::intake_route};

pub async fn admit_text_intake(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
) -> IntakeAdmission {
    if (!submission.attachments.is_empty()
        || !submission.preloaded_uploads.is_empty()
        || submission.has_nonportable_uploads)
        && let Err(reason) = deps.shared.require_input(
            &submission.provider,
            crate::domain::provider::ProviderInput::Attachment,
        )
    {
        return IntakeAdmission::Blocked {
            reason: IntakeBlockedReason::AttachmentUnavailable {
                detail: reason.into(),
            },
        };
    }
    let request = &submission.request;
    let channel = request.channel_id.get();
    let routing = crate::logging::intake_stage::Span::start(request.user_msg_id.get(), "route");
    let gate = deps
        .shared
        .dispatch
        .admission_gate(channel)
        .read_owned()
        .await;
    let mut decision = match adk_runtime::services::remote_agent_mailbox::local_input_excluded(
        deps.shared.pg_pool.as_ref(),
        channel,
        request.user_msg_id.get(),
    )
    .await
    {
        Ok(true) => IntakeAdmission::WriterBlocked {
            cause: "local_input_excluded",
            reason: IntakeBlockedReason::RoutingDependencyFailed {
                detail: crate::config::remote_agents::LOCAL_BLOCKED.into(),
            },
        },
        Err(_) => IntakeAdmission::Transient(
            super::TransientIntake::Postgres("remote mailbox history"),
            Vec::new(),
        ),
        Ok(false) => match intake_route::unread_writer(submission.provider.as_str(), channel) {
            Some(remote) if submission.owner.is_none() || deps.shared.pg_pool.is_none() => {
                leave_unread(remote)
            }
            unread => super::admission::admit_after_remote_check(deps, submission, unread).await,
        },
    };
    if let IntakeAdmission::Local(permit) = &mut decision {
        permit.admission = Some(gate);
    }
    let reason =
        |value: &dyn std::fmt::Debug| Some(format!("channel_id={channel} reason={value:?}"));
    let (result, fields) = match &decision {
        IntakeAdmission::Local(_) => ("local", None),
        IntakeAdmission::Forwarded {
            target_instance_id,
            outbox_id,
        } => (
            "forwarded",
            Some(format!(
                "channel_id={channel} target_instance_id={target_instance_id:?} outbox_id={outbox_id}"
            )),
        ),
        IntakeAdmission::SkippedDuplicate => ("duplicate", None),
        IntakeAdmission::ConsumedToHold => ("existing_custody", None),
        IntakeAdmission::HeldOnPeer => ("peer_custody", None),
        IntakeAdmission::DeferredOpenRoute {
            target_instance_id, ..
        } => (
            "open_route",
            Some(format!(
                "channel_id={channel} reason=open_route target_instance_id={target_instance_id:?}"
            )),
        ),
        IntakeAdmission::DeferredWriterBoot(detail, _) => ("writer_boot_hold", reason(detail)),
        IntakeAdmission::ReplayDeferred(defer) => ("replay_deferred", reason(defer)),
        IntakeAdmission::Transient(wait, _) => ("transient", reason(wait)),
        IntakeAdmission::Blocked { reason: blocked } => ("blocked", reason(blocked)),
        IntakeAdmission::WriterBlocked { cause, reason } => (
            "writer_blocked",
            Some(format!(
                "channel_id={channel} reason={cause} placement={reason:?}"
            )),
        ),
    };
    routing.finish_with_fields(result, fields.as_deref());
    decision
}

pub(super) async fn admit(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    channel_id: &str,
) -> Option<IntakeAdmission> {
    let provider = submission.provider.as_str();
    let channel = submission.request.channel_id.get();
    let mut observed = intake_route::observe_input_placement(provider, channel).await;
    let transient = |observed: &Result<IntakeRoute, _>| {
        intake_route::transient_placement(provider, channel, observed.as_ref().ok()?)
    };
    if let Some(reason @ (TransientIntake::WriterStarting | TransientIntake::ExecutionRead)) =
        transient(&observed)
        && let Some(snapshot) = cutover::boot_snapshot()
        && (reason == TransientIntake::ExecutionRead
            || snapshot.execution_for(channel, provider).is_none())
        && let (Some(pool), Some(local)) = (&deps.shared.pg_pool, snapshot.configured_id())
    {
        let read_pool = snapshot.execution_read_pool(pool);
        let home = intake_route::site_executor(provider, channel);
        match execution::read_refresh(pool, &read_pool, provider, channel, local, home.as_deref())
            .await
            .0
        {
            Err(error) if error.remote_owner.is_some() => {
                snapshot.suspend_execution_observation(provider, channel, error);
                observed = intake_route::observe_input_placement(provider, channel).await;
            }
            Err(error) if error.temporary => {
                return Some(IntakeAdmission::Transient(
                    TransientIntake::ExecutionRead,
                    Vec::new(),
                ));
            }
            _ => {}
        }
    }
    if let Some(reason) = transient(&observed) {
        return Some(IntakeAdmission::Transient(reason, Vec::new()));
    }
    match observed {
        Err(_) if intake_route::routed_home(provider, channel).is_some() => None,
        Err(remote) => Some(leave_unread(remote)),
        Ok(IntakeRoute::Hold(detail)) => {
            Some(match intake_route::check_hold(provider, channel, &detail) {
                Ok(()) => IntakeAdmission::DeferredWriterBoot(
                    detail,
                    super::admission::turn_mode_uploads(deps, submission, channel_id).await,
                ),
                Err("startup_failed") if intake_route::startup_failed(provider, channel) => {
                    IntakeAdmission::Blocked {
                        reason: IntakeBlockedReason::WriterStartupFailed,
                    }
                }
                Err(cause) => IntakeAdmission::WriterBlocked {
                    cause,
                    reason: IntakeBlockedReason::RoutingDependencyFailed { detail },
                },
            })
        }
        Ok(IntakeRoute::Unselected | IntakeRoute::Gateway) => None,
    }
}

pub(super) fn leave_unread(remote: intake_route::RemoteWriter) -> IntakeAdmission {
    IntakeAdmission::WriterBlocked {
        cause: "remote_writer",
        reason: IntakeBlockedReason::RemoteOWriter {
            owner_instance_id: remote.owner,
        },
    }
}
