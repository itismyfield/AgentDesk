use super::{IntakeAdmission, IntakeBlockedReason, IntakeDeps, IntakeRoute, IntakeSubmission};
use crate::services::discord::catch_up::o_threads;
use crate::services::tui_o::cutover::{self, intake_route};

/// The live gate can otherwise enqueue busy input before central text admission.
pub(in crate::services::discord::router) async fn finish_remote_live(
    http: &std::sync::Arc<poise::serenity_prelude::Http>,
    provider: &crate::services::provider::ProviderKind,
    channel: poise::serenity_prelude::ChannelId,
) -> bool {
    let Some(remote) = intake_route::remote_writer(provider.as_str(), channel.get()) else {
        return false;
    };
    let reason = remote_reason(http, channel, remote).await;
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
            reason: remote_reason(deps.http, request.channel_id, remote).await,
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
            reason: remote_reason(deps.http, submission.request.channel_id, remote).await,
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

async fn remote_reason(
    http: &std::sync::Arc<poise::serenity_prelude::Http>,
    channel: poise::serenity_prelude::ChannelId,
    remote: intake_route::RemoteWriter,
) -> IntakeBlockedReason {
    if !o_threads::recoverable_remote_source(http, channel).await {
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
