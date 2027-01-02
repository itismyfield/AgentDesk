use crate::db::dispatched_sessions::hosted_execution::external;
use crate::db::intake_outbox_status::IntakeOutboxStatus;
use crate::services::chat::queue::transport::IntakeDeps;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::cluster::intake_router_hook::{
    IntakeBlockedReason, IntakeRouterContext, IntakeRouterDecision, ResolvedSessionOwner,
    TransientIntake,
};
use crate::services::cluster::intake_routing_config::OwnerAuthorityChannelOptIn;
use crate::services::tui_o::cutover::intake_route::{self, IntakeRoute};
use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

use crate::services::cluster::intake_router_hook::owner_record::input_start as routed;

mod admission;
pub use writer_hold::admit_text_intake;
#[path = "../../discord/receive/forwarded_attachment.rs"]
pub mod attachment;
pub mod boot_custody;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod boot_probe;
pub mod custody_notice_delay;
#[cfg(any(test, feature = "test-support"))]
pub use boot_custody::abort_transient_watch_for_test;
pub(in crate::services::chat) mod local_turn;
mod notice;
pub mod policy_channel;
pub(super) mod queued;
pub mod replay_admission;
mod writer_hold;
#[cfg(any(test, feature = "test-support"))]
pub use upload_take::after_upload_take;
mod skill;
fn mark_forwarded_recv(admission: &IntakeAdmission, submission: &IntakeSubmission) {
    if matches!(admission, IntakeAdmission::Forwarded { .. }) {
        let message = submission.request.user_msg_id.get();
        crate::logging::intake_stage::mark(message, "recv", None);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod upload_take;

pub(in crate::services::chat) use boot_custody::{watch_notice_sources, writer_boot_held};
use notice::{BlockedNotice, notify_blocked_intake};
#[cfg(unix)]
pub use queued::fail_unstartable_front;
pub(crate) use queued::joined_intervention;
pub use queued::start_owner_front;
pub use skill::dispatch_skill_intake;

use submission::permanent_refusal;
pub use submission::{
    IntakeAdmission, IntakeOrigin, IntakeSubmission, LocalAdmissionPermit, SourceDisposition,
};
mod submission {
    use super::super::start::{IntakeRequest, provider_dispatch::OwnerTurn};
    use super::{AttachmentDescriptor, IntakeBlockedReason, TransientIntake, replay_admission};
    use crate::domain::provider::{Feature, ProviderDescriptor, ProviderKind};
    use crate::services::cluster::attachment_transfer::uploads::{PendingUploads, Upload};
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum IntakeOrigin {
        LiveMessage,
        QueuedDrain(
            (
                std::time::Instant,
                Option<crate::services::turn_orchestrator::QueuedRoute>,
            ),
        ),
        SlashSkill,
        RawAttachment,
    }

    pub(super) fn permanent_refusal(reason: &IntakeBlockedReason) -> bool {
        matches!(
            reason,
            IntakeBlockedReason::NonPortableAttachmentForeignOwner { .. }
                | IntakeBlockedReason::NonPortableAttachmentRoutedTarget { .. }
                | IntakeBlockedReason::AttachmentUnavailable { .. }
                | IntakeBlockedReason::StreamRequired
                | IntakeBlockedReason::ChannelUnknown { .. }
                | IntakeBlockedReason::ExternalSessionUnbound
                | IntakeBlockedReason::WriterStartupFailed
        )
    }

    pub struct IntakeSubmission {
        pub provider: ProviderKind,
        pub request: IntakeRequest,
        pub origin: IntakeOrigin,
        pub has_nonportable_uploads: bool,
        pub attachments: Vec<AttachmentDescriptor>,
        pub preloaded_uploads: PendingUploads,
        pub owner: Option<OwnerTurn>,
    }

    #[derive(Debug)]
    pub struct LocalAdmissionPermit {
        pub(super) delivery: Option<i64>,
        pub(super) admission: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
        pub(super) channel_id: crate::domain::ids::ChannelId,
        pub(super) request_owner: crate::domain::ids::UserId,
        pub(super) provider: ProviderKind,
        pub(super) prepared_uploads: PendingUploads,
    }

    impl LocalAdmissionPermit {
        pub fn attachment_input(
            &self,
            describe: fn(&ProviderKind) -> Feature<&'static ProviderDescriptor>,
        ) -> Feature<(&'static ProviderDescriptor, &[Upload])> {
            let provider = describe(&self.provider)?;
            Ok((provider, &self.prepared_uploads))
        }

        pub(super) fn for_submission(submission: &IntakeSubmission) -> Self {
            Self {
                delivery: None,
                admission: None,
                provider: submission.provider.clone(),
                channel_id: submission.request.channel_id,
                request_owner: submission.request.request_owner,
                prepared_uploads: Vec::new(),
            }
        }

        pub(super) fn permits_submission(&self, submission: &IntakeSubmission) -> bool {
            self.provider == submission.provider
                && self.channel_id == submission.request.channel_id
                && self.request_owner == submission.request.request_owner
        }
    }

    #[derive(Debug)]
    pub enum IntakeAdmission {
        Local(LocalAdmissionPermit),
        DeferredWriterBoot(String, Result<PendingUploads, IntakeBlockedReason>),
        Transient(TransientIntake, PendingUploads),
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
        HeldOnPeer,
        ReplayDeferred(replay_admission::ReplayDefer),
        DeferredOpenRoute {
            target_instance_id: String,
            prepared_uploads: PendingUploads,
            retry_after: Option<std::time::Duration>,
        },
        Blocked {
            reason: IntakeBlockedReason,
        },
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum SourceDisposition {
        Checkpoint,
        Refused,
        LeaveUnread,
    }
}
pub use text_intake::{
    dispatch_live_text_intake, dispatch_text_intake, finish_nonlocal_attachment_admission,
};
mod text_intake {
    use super::*;
    pub async fn dispatch_text_intake(
        deps: &IntakeDeps<'_>,
        submission: IntakeSubmission,
    ) -> Result<SourceDisposition, crate::services::chat::Error> {
        let admission = admit_text_intake(deps, &submission).await;
        finish_admission(deps, admission, submission).await
    }

    pub fn dispatch_live_text_intake<'a>(
        deps: &'a IntakeDeps<'_>,
        submission: IntakeSubmission,
        checkpoint: Box<dyn FnOnce() + Send + 'a>,
    ) -> BoxedIntake<'a> {
        Box::pin(async move {
            let admission = admit_text_intake(deps, &submission).await;
            #[cfg(all(any(test, feature = "test-support"), unix))]
            boot_probe::after_preflight(&submission).await;
            finish_deferred(deps, admission, submission, checkpoint).await
        })
    }

    pub async fn finish_nonlocal_attachment_admission(
        deps: &IntakeDeps<'_>,
        admission: IntakeAdmission,
        submission: IntakeSubmission,
        receiver: &crate::services::chat::Data,
    ) -> Result<(), crate::services::chat::Error> {
        mark_forwarded_recv(&admission, &submission);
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
        let request = &submission.request;
        let (channel_id, message_id) = (request.channel_id, request.user_msg_id);
        let checkpoint = move || {
            receiver.checkpoint(channel_id, message_id);
        };
        finish_deferred(deps, admission, submission, checkpoint).await
    }

    async fn finish_deferred(
        deps: &IntakeDeps<'_>,
        admission: IntakeAdmission,
        submission: IntakeSubmission,
        checkpoint: impl FnOnce(),
    ) -> Result<(), crate::services::chat::Error> {
        let disposition = Box::pin(finish_admission(deps, admission, submission)).await?;
        if disposition != SourceDisposition::LeaveUnread {
            checkpoint();
        }
        Ok(())
    }

    async fn finish_admission(
        deps: &IntakeDeps<'_>,
        admission: IntakeAdmission,
        mut submission: IntakeSubmission,
    ) -> Result<SourceDisposition, crate::services::chat::Error> {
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
                let notice = BlockedNotice::Refused(Some(cause));
                return Ok(notify_blocked_intake(deps, &submission, reason, notice).await);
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
                if let Some(outcome) = enqueue_live_submission(deps, submission, false, None).await
                {
                    let site = "open_route_deferred";
                    let verdict =
                        super::super::lost_notice::notify_if_lost(deps.shared, ids, &outcome, site);
                    if verdict.await == super::super::lost_notice::EnqueueVerdict::Pending {
                        return Err(
                            format!("open-route input {} awaits owner admission", ids.1).into()
                        );
                    }
                }
            }
            IntakeAdmission::ReplayDeferred(defer) => {
                if defer == replay_admission::ReplayDefer::LookupFailed {
                    let reason = IntakeBlockedReason::RoutingDependencyFailed {
                        detail: "기존 실행 여부를 확인하지 못해 새 실행을 보류했습니다.".into(),
                    };
                    notify_blocked_intake(deps, &submission, &reason, BlockedNotice::Held).await;
                }
                let why = format!("replay check deferred ({defer:?})");
                hold_in_custody(deps, submission, why).await?;
            }
            IntakeAdmission::Blocked { ref reason } => {
                let notice = match reason {
                    IntakeBlockedReason::OwnerLookupFailed { .. } => BlockedNotice::Held,
                    _ => BlockedNotice::Refused(None),
                };
                return Ok(notify_blocked_intake(deps, &submission, reason, notice).await);
            }
            IntakeAdmission::Forwarded { .. }
            | IntakeAdmission::SkippedDuplicate
            | IntakeAdmission::ConsumedToHold
            | IntakeAdmission::HeldOnPeer => {}
        }
        Ok(SourceDisposition::Checkpoint)
    }
}
pub use local_turn::finish_admitted_local;
type BoxedIntake<'a, T = ()> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<T, super::super::Error>> + Send + 'a>,
>;

async fn hold_in_custody(
    deps: &IntakeDeps<'_>,
    submission: IntakeSubmission,
    why: String,
) -> Result<(), super::super::Error> {
    let channel_id = submission.request.channel_id.get();
    let unprepared = !submission.attachments.is_empty();
    if unprepared || !defer_with_all_sources(deps, submission).await {
        return Err(format!("{why}; channel {channel_id} refused custody").into());
    }
    Ok(())
}

fn defer_with_all_sources<'a>(
    deps: &'a IntakeDeps<'_>,
    submission: IntakeSubmission,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
    Box::pin(defer_live_submission(deps, submission, true))
}

pub use enqueue::defer_live_submission;
use enqueue::{enqueue_live_submission, live_enqueue_committed};
mod enqueue {
    use super::{IntakeDeps, IntakeOrigin, IntakeSubmission};
    pub async fn defer_live_submission(
        deps: &IntakeDeps<'_>,
        submission: IntakeSubmission,
        all_sources: bool,
    ) -> bool {
        enqueue_live_submission(deps, submission, all_sources, None)
            .await
            .as_ref()
            .is_none_or(live_enqueue_committed)
    }

    pub(super) fn live_enqueue_committed(
        outcome: &crate::services::chat::MailboxEnqueueOutcome,
    ) -> bool {
        let duplicate = matches!(
            outcome.refusal_reason,
            Some(crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued)
        );
        (outcome.enqueued || outcome.merged || duplicate) && outcome.persistence_error.is_none()
    }

    pub(super) async fn enqueue_live_submission(
        deps: &IntakeDeps<'_>,
        submission: IntakeSubmission,
        all_sources: bool,
        custody: Option<crate::services::chat::queue::EnqueueCustody>,
    ) -> Option<crate::services::chat::MailboxEnqueueOutcome> {
        if matches!(submission.origin, IntakeOrigin::QueuedDrain(_)) {
            return None;
        }
        let request = submission.request;
        let channel_id = request.channel_id;
        let mut intervention = super::super::answer_style::build_race_requeued_intervention(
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
        super::super::answer_style::append_queued_sources(
            &mut intervention,
            absorbed.filter(|&source| all_sources && source != request.user_msg_id),
            request.preserve_on_cancel,
        );
        let verified_single = request.prompt_origin.verified_human()
            && (request.source_message_ids.is_empty()
                || request.source_message_ids.as_slice() == [request.user_msg_id]);
        let intervention = intervention.with_verified_human_origin(verified_single);
        let outcome = crate::services::chat::queue::mailbox_enqueue_live_intervention(
            deps.shared,
            &submission.provider,
            channel_id,
            intervention,
            custody,
        )
        .await;
        Some(outcome)
    }
}

#[cfg(test)]
mod tests;

pub use crate::services::chat::shared_state::AttachmentDescriptor;
