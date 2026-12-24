use poise::serenity_prelude as serenity;

use super::{IntakeAdmission, LocalAdmissionPermit};
use crate::services::discord::{
    HistoryItem, HistoryType, auto_restore_session, bootstrap_thread_session,
};

pub(crate) type AttachmentAdmissionGate = Result<LocalAdmissionPermit, IntakeAdmission>;

pub(crate) fn resolve_attachment_admission(admission: IntakeAdmission) -> AttachmentAdmissionGate {
    match admission {
        IntakeAdmission::Local(permit) => Ok(permit),
        nonlocal => Err(nonlocal),
    }
}

/// A non-local attachment is received here once its outbox row hands it to the owning node.
pub(super) fn mark_forwarded_recv(
    admission: &IntakeAdmission,
    submission: &super::IntakeSubmission,
) {
    if matches!(admission, IntakeAdmission::Forwarded { .. }) {
        let message = submission.request.user_msg_id.get();
        crate::logging::intake_stage::mark(message, "recv", None);
    }
}

pub(in crate::services::discord) async fn prepare_catch_up_uploads(
    http: Option<&std::sync::Arc<serenity::Http>>,
    shared: &crate::services::discord::SharedData,
    provider: &crate::services::provider::ProviderKind,
    message: &serenity::Message,
) -> Result<Option<crate::services::cluster::attachment_transfer::uploads::PendingUploads>, String>
{
    use super::message_handler::{describe_attachments, prepare_portable_attachments};
    use super::notice::{BlockedInput, refuse_input};
    use crate::services::cluster::attachment_transfer::{
        AttachmentMessageIdentity, store::ReadError,
    };

    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("no Postgres for recovered O attachments")?;
    let identity = AttachmentMessageIdentity {
        provider: provider.as_str().to_string(),
        channel_id: message.channel_id.to_string(),
        user_msg_id: message.id.to_string(),
    };
    let detail =
        match prepare_portable_attachments(Some(pool), identity, &describe_attachments(message))
            .await
        {
            Ok(uploads) => return Ok(Some(uploads)),
            Err(ReadError::Rejected(detail)) => detail,
            Err(error) => return Err(error.to_string()),
        };
    let http = http.ok_or("no Discord client to refuse the recovered attachments")?;
    let input = BlockedInput {
        provider: provider.clone(),
        channel: message.channel_id,
        message: message.id,
        sources: Vec::new(),
    };
    let reason = super::IntakeBlockedReason::AttachmentUnavailable { detail };
    match refuse_input(http, &input, &reason).await {
        true => Ok(None),
        false => Err("recovered attachment refusal was not delivered".into()),
    }
}

async fn record_upload_history(
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
    channel_id: serenity::ChannelId,
    upload_records: &[crate::services::cluster::attachment_transfer::uploads::Upload],
) {
    if upload_records.is_empty() {
        return;
    }
    let mut data = shared.core.lock().await;
    if let Some(session) = data.sessions.get_mut(&channel_id) {
        session
            .history
            .extend(upload_records.iter().map(|upload| HistoryItem {
                item_type: HistoryType::User,
                content: upload.history_record(),
            }));
    }
}

pub(in crate::services::discord::router) async fn prepare_admitted_live_attachments(
    deps: &super::super::message_handler::IntakeDeps<'_>,
    local_permit: &LocalAdmissionPermit,
    channel_id: serenity::ChannelId,
    effective_channel_id: serenity::ChannelId,
    attachments: &[super::super::message_handler::AttachmentDescriptor],
) -> Result<
    crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    super::super::super::Error,
> {
    if attachments.is_empty() {
        return Ok(Vec::new());
    }
    if !local_permit.prepared_uploads.is_empty() {
        record_upload_history(deps.shared, channel_id, &local_permit.prepared_uploads).await;
        return Ok(local_permit.prepared_uploads.clone());
    }
    let ctx = deps.ctx_for_chained_dispatch.ok_or_else(|| {
        std::io::Error::other("live attachment preparation requires a gateway context")
    })?;

    restore_thread_session(deps, ctx, channel_id, effective_channel_id).await;

    let attachment_permit =
        super::super::message_handler::LocalAttachmentPreparationPermit::after_local_admission();
    let upload_records = super::super::message_handler::prepare_admitted_local_attachment(
        deps.http,
        channel_id,
        attachments,
        deps.shared,
        &attachment_permit,
    )
    .await?;
    record_upload_history(deps.shared, channel_id, &upload_records).await;
    Ok(upload_records)
}

pub(in crate::services::discord::router) async fn restore_thread_session(
    deps: &super::super::message_handler::IntakeDeps<'_>,
    ctx: &serenity::Context,
    channel_id: serenity::ChannelId,
    effective_channel_id: serenity::ChannelId,
) {
    auto_restore_session(deps.shared, channel_id, ctx).await;
    if effective_channel_id != channel_id {
        let needs_parent = {
            let data = deps.shared.core.lock().await;
            !data.sessions.contains_key(&channel_id)
        };
        if needs_parent {
            auto_restore_session(deps.shared, effective_channel_id, ctx).await;
            let parent_path = {
                let data = deps.shared.core.lock().await;
                data.sessions
                    .get(&effective_channel_id)
                    .and_then(|session| session.current_path.clone())
            };
            if let Some(path) = parent_path {
                bootstrap_thread_session(deps.shared, channel_id, &path, deps.http, deps.cache)
                    .await;
            }
        }
    }
}
