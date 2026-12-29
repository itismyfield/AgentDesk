use super::{IntakeOrigin, IntakeSubmission, SourceDisposition, dispatch_text_intake};
use crate::domain::provider::ProviderKind;

pub async fn dispatch_skill_intake(
    deps: &crate::services::discord::queue_io::transport::IntakeDeps<'_>,
    provider: ProviderKind,
    channel_id: crate::domain::ids::ChannelId,
    user_msg_id: crate::domain::ids::MessageId,
    request_owner: crate::domain::ids::UserId,
    request_owner_name: String,
    prompt: String,
) -> Result<SourceDisposition, super::super::super::Error> {
    let submission = IntakeSubmission {
        provider,
        request: super::super::message_handler::IntakeRequest {
            intake_outbox_id: None,
            channel_id,
            user_msg_id,
            source_message_ids: Vec::new(),
            request_owner,
            request_owner_name,
            user_text: prompt,
            reply_to_user_message: false,
            defer_watcher_resume: false,
            wait_for_completion: false,
            merge_consecutive: false,
            reply_context: None,
            has_reply_boundary: false,
            dm_hint: None,
            turn_kind: super::super::TurnKind::Foreground,
            prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
            preserve_on_cancel: false,
        },
        origin: IntakeOrigin::SlashSkill,
        has_nonportable_uploads: false,
        attachments: Vec::new(),
        preloaded_uploads: Vec::new(),
        owner: None,
    };
    dispatch_text_intake(deps, submission).await
}
