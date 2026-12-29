use crate::domain::ids::ChannelId;
use poise::serenity_prelude as serenity;

use super::{IntakeAdmission, LocalAdmissionPermit};
use crate::services::discord::{
    HistoryItem, HistoryType, auto_restore_session, bootstrap_thread_session,
};

pub type AttachmentAdmissionGate = Result<LocalAdmissionPermit, IntakeAdmission>;

pub fn resolve_attachment_admission(admission: IntakeAdmission) -> AttachmentAdmissionGate {
    match admission {
        IntakeAdmission::Local(permit) => Ok(permit),
        nonlocal => Err(nonlocal),
    }
}

pub async fn prepare_catch_up_uploads(
    shared: &crate::services::discord::SharedData,
    provider: &crate::domain::provider::ProviderKind,
    message: &serenity::Message,
) -> Result<crate::services::cluster::attachment_transfer::uploads::PendingUploads, String> {
    use super::super::message_handler::attachments::{
        describe_attachments, prepare_portable_attachments,
    };
    use crate::services::cluster::attachment_transfer::AttachmentMessageIdentity;

    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("no Postgres for recovered O attachments")?;
    let identity = AttachmentMessageIdentity {
        provider: provider.as_str().to_string(),
        channel_id: message.channel_id.to_string(),
        user_msg_id: message.id.to_string(),
    };
    prepare_portable_attachments(Some(pool), identity, &describe_attachments(message))
        .await
        .map_err(|error| error.to_string())
}

async fn record_upload_history(
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
    channel_id: ChannelId,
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

pub async fn prepare_admitted_live_attachments(
    deps: &crate::services::discord::queue_io::transport::IntakeDeps<'_>,
    local_permit: &LocalAdmissionPermit,
    channel_id: ChannelId,
    effective_channel_id: ChannelId,
    attachments: &[super::super::message_handler::attachments::AttachmentDescriptor],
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
    let ctx = deps.ctx_for_chained_dispatch.as_ref().ok_or_else(|| {
        std::io::Error::other("live attachment preparation requires a gateway context")
    })?;

    restore_thread_session(deps, ctx, channel_id, effective_channel_id).await;

    let attachment_permit =
        super::super::message_handler::LocalAttachmentPreparationPermit::after_local_admission();
    let upload_records = super::super::message_handler::prepare_admitted_local_attachment(
        &deps.io,
        channel_id,
        attachments,
        deps.shared,
        &attachment_permit,
    )
    .await?;
    record_upload_history(deps.shared, channel_id, &upload_records).await;
    Ok(upload_records)
}

pub async fn restore_thread_session(
    deps: &crate::services::discord::queue_io::transport::IntakeDeps<'_>,
    ctx: &crate::services::discord::shared_state::TurnIo,
    channel_id: ChannelId,
    effective_channel_id: ChannelId,
) {
    auto_restore_session(deps.shared, channel_id, ctx).await;
    if effective_channel_id != channel_id {
        let needs_parent = {
            let data = deps.shared.core.lock().await;
            !data.sessions.contains_key(&channel_id)
        };
        if needs_parent {
            let configured = auto_restore_session(deps.shared, effective_channel_id, ctx)
                .await
                .filter(|path| std::path::Path::new(path).is_dir());
            let parent_path = {
                let data = deps.shared.core.lock().await;
                data.sessions
                    .get(&effective_channel_id)
                    .and_then(|session| session.current_path.as_ref())
                    .map(|path| configured.unwrap_or_else(|| path.clone()))
            };
            if let Some(path) = parent_path {
                bootstrap_thread_session(
                    deps.shared,
                    channel_id,
                    &path,
                    &deps.io,
                    deps.cache.as_ref(),
                )
                .await;
            }
        }
    }
}
