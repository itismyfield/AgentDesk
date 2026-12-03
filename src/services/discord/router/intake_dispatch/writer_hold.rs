use super::{
    IntakeAdmission, IntakeBlockedReason, IntakeDeps, IntakeOrigin, IntakeRoute, IntakeSubmission,
};
use crate::services::discord::{SharedData, catch_up::o_threads, remote_o_hold};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::cutover::{self, intake_route};
use poise::serenity_prelude::{ChannelId, Http, Message, MessageId};
use std::sync::Arc;

/// The live gate can otherwise enqueue busy input before central text admission.
pub(in crate::services::discord::router) async fn finish_remote_live(
    http: &Arc<Http>,
    shared: &SharedData,
    provider: &ProviderKind,
    message: &Message,
) -> bool {
    let channel = message.channel_id;
    let Some(remote) = intake_route::remote_writer(provider.as_str(), channel.get()) else {
        return false;
    };
    let reason = remote_reason(http, shared, provider, channel, Some(message.id), remote).await;
    super::notice::notify_blocked_source(http, provider, channel, &reason).await;
    true
}

pub(crate) async fn admit_text_intake(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
) -> IntakeAdmission {
    let request = &submission.request;
    let channel = request.channel_id.get();
    // Remote ownership leaves the Discord source unread even if local consent or replay could
    // otherwise take custody. The placement check below repeats this after asynchronous preflight.
    if let Some(remote) = intake_route::remote_writer(submission.provider.as_str(), channel) {
        return IntakeAdmission::WriterBlocked {
            reason: submission_reason(deps, submission, remote).await,
        };
    }
    super::admit_after_remote_check(deps, submission).await
}

pub(super) async fn admit(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    channel_id: &str,
) -> Option<IntakeAdmission> {
    let provider = submission.provider.as_str();
    let channel = submission.request.channel_id.get();
    super::confirm_awaited_codex_turn(&submission.provider, channel).await;
    match intake_route::observe_input_placement(provider, channel).await {
        Err(remote) => Some(IntakeAdmission::WriterBlocked {
            reason: submission_reason(deps, submission, remote).await,
        }),
        Ok(IntakeRoute::Hold(detail)) => {
            if cutover::codex_turn_awaited(channel).is_some() {
                return Some(IntakeAdmission::DeferredTurnMode(
                    super::turn_mode_uploads(deps, submission, channel_id).await,
                ));
            }
            if super::boot_custody::can_hold(provider, channel) {
                return Some(IntakeAdmission::DeferredWriterBoot(
                    super::turn_mode_uploads(deps, submission, channel_id).await,
                ));
            }
            Some(blocked(detail))
        }
        Ok(IntakeRoute::Unselected | IntakeRoute::Gateway) => None,
    }
}

async fn submission_reason(
    deps: &IntakeDeps<'_>,
    submission: &IntakeSubmission,
    remote: intake_route::RemoteWriter,
) -> IntakeBlockedReason {
    let source = matches!(
        submission.origin,
        IntakeOrigin::LiveMessage | IntakeOrigin::RawAttachment
    )
    .then_some(submission.request.user_msg_id);
    remote_reason(
        deps.http,
        deps.shared,
        &submission.provider,
        submission.request.channel_id,
        source,
        remote,
    )
    .await
}

async fn remote_reason(
    http: &Arc<Http>,
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    source: Option<MessageId>,
    remote: intake_route::RemoteWriter,
) -> IntakeBlockedReason {
    if let Some(source) = source.filter(|_| remote.pg_owner) {
        // The exact message is now recoverable for a deadline notice even if active-thread
        // discovery is unavailable. A failed write cannot silently take this path.
        if let Err(error) = remote_o_hold::remember(shared, provider, channel, &[source]).await {
            tracing::warn!(%channel, %source, %error, "could not persist remote O hold");
            return IntakeBlockedReason::RoutingDependencyFailed {
                detail: remote.detail,
            };
        }
    } else if !o_threads::recoverable_remote_source(http, channel).await {
        return IntakeBlockedReason::RoutingDependencyFailed {
            detail: remote.detail,
        };
    }
    tracing::info!(%channel, owner = %remote.owner, "O input left unread for its remote writer");
    IntakeBlockedReason::RemoteOWriter {
        owner_instance_id: remote.owner,
    }
}

fn blocked(detail: String) -> IntakeAdmission {
    IntakeAdmission::WriterBlocked {
        reason: IntakeBlockedReason::RoutingDependencyFailed { detail },
    }
}
