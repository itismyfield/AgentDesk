use poise::serenity_prelude as serenity;

use super::{IntakeAdmission, LocalAdmissionPermit};
use crate::services::discord::{
    HistoryItem, HistoryType, auto_restore_session, auto_restore_session_with_dm_hint,
    bootstrap_thread_session,
};

pub(crate) type AttachmentAdmissionGate = Result<LocalAdmissionPermit, IntakeAdmission>;

fn resolve_attachment_admission_with<T>(
    admission: IntakeAdmission,
    on_local: impl FnOnce(LocalAdmissionPermit) -> T,
) -> Result<T, IntakeAdmission> {
    match admission {
        IntakeAdmission::Local(permit) => Ok(on_local(permit)),
        nonlocal => Err(nonlocal),
    }
}

pub(crate) fn resolve_attachment_admission(admission: IntakeAdmission) -> AttachmentAdmissionGate {
    resolve_attachment_admission_with(admission, std::convert::identity)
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
    shared: &crate::services::discord::SharedData,
    provider: &crate::services::provider::ProviderKind,
    message: &serenity::Message,
) -> Result<crate::services::cluster::attachment_transfer::uploads::PendingUploads, String> {
    use super::message_handler::{describe_attachments, prepare_portable_attachments};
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
    prepare_portable_attachments(pool, identity, &describe_attachments(message)).await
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
    is_dm: bool,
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

    auto_restore_session_with_dm_hint(deps.shared, channel_id, ctx, Some(is_dm)).await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::cluster::intake_router_hook::IntakeBlockedReason;

    fn nonlocal_admissions() -> Vec<IntakeAdmission> {
        vec![
            IntakeAdmission::Forwarded {
                target_instance_id: "foreign".to_string(),
                outbox_id: 7,
            },
            IntakeAdmission::SkippedDuplicate,
            IntakeAdmission::DeferredOpenRoute {
                target_instance_id: "foreign".to_string(),
                prepared_uploads: Vec::new(),
            },
            IntakeAdmission::Blocked {
                reason: IntakeBlockedReason::RoutingDependencyFailed {
                    detail: "unavailable".to_string(),
                },
            },
        ]
    }

    #[test]
    fn nonlocal_attachment_admission_never_runs_local_materialization() {
        for admission in nonlocal_admissions() {
            let root = tempfile::tempdir().expect("temporary attachment root");
            let marker = root.path().join("materialized");
            let mut local_sessions = Vec::new();

            let outcome = resolve_attachment_admission_with(admission, |permit| {
                local_sessions.push("session");
                std::fs::write(&marker, b"upload").expect("write materialization marker");
                permit
            });

            assert!(outcome.is_err());
            assert!(local_sessions.is_empty());
            assert!(!marker.exists());
        }
    }

    #[test]
    fn local_attachment_admission_runs_materialization_once() {
        let root = tempfile::tempdir().expect("temporary attachment root");
        let marker = root.path().join("materialized");
        let mut local_sessions = Vec::new();

        let outcome = resolve_attachment_admission_with(
            IntakeAdmission::Local(LocalAdmissionPermit {
                channel_id: serenity::ChannelId::new(1),
                request_owner: serenity::UserId::new(2),
                prepared_uploads: Vec::new(),
            }),
            |permit| {
                local_sessions.push("session");
                std::fs::write(&marker, b"upload").expect("write materialization marker");
                permit
            },
        );

        assert!(outcome.is_ok());
        assert_eq!(local_sessions, vec!["session"]);
        assert_eq!(std::fs::read(marker).expect("read marker"), b"upload");
    }
}
