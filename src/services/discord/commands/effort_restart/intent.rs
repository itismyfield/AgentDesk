use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::codex::herdr_turn::restart_intent::EffortResume;
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::effort_intent::{Cut, EffortRestart, Request};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};

pub(super) type Intent = EffortRestart<PendingQueueItem>;

pub(super) async fn stored(shared: &SharedData, channel: ChannelId) -> Option<Intent> {
    read(&shared.mailbox_peek(channel)?).await.ok().flatten()
}

async fn read(mailbox: &ChannelMailboxHandle) -> Result<Option<Intent>, String> {
    mailbox
        .v2_request(|slot| match slot {
            Some(owner) => owner.stored_effort(),
            None => Ok(None),
        })
        .await
}

pub(super) async fn record(
    shared: &SharedData,
    channel: ChannelId,
    request: Request,
) -> Result<Intent, String> {
    let generation = crate::services::discord::runtime_store::process_generation();
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("owner not adopted")?;
            owner.prepare_effort(Some(request), channel.get(), generation)
        })
        .await
}

pub(in crate::services::discord) async fn cancel(
    shared: &SharedData,
    channel: ChannelId,
    operation: String,
) -> Result<bool, String> {
    shared
        .mailbox(channel)
        .v2_request(move |slot| {
            slot.as_mut()
                .ok_or("owner not adopted")?
                .cancel_effort(&operation)
        })
        .await
}

pub(super) fn prepared(
    provider: &crate::services::provider::ProviderKind,
    channel: ChannelId,
    logical: &str,
    operation: String,
    native_session: String,
    interrupted_episode: Option<String>,
    herdr: Option<String>,
) -> Request {
    let bound = super::witness::bound(provider, channel.get(), logical);
    Request {
        operation,
        native_session,
        interrupted_episode,
        desired_revision: chrono::Utc::now().timestamp_millis().max(0) as u64,
        ready: false,
        cut: Some(Cut {
            tmux: logical.into(),
            bind_nonce: bound.ok().flatten().map(|bound| bound.nonce().to_string()),
            herdr,
        }),
    }
}

pub(in crate::services::discord) async fn record_herdr(
    shared: &SharedData,
    channel: ChannelId,
    execution: &HostedExecution,
    native_session: String,
    interrupted_episode: Option<String>,
) -> Result<String, String> {
    let request = prepared(
        &shared.provider,
        channel,
        &execution.owner.logical_key,
        uuid::Uuid::new_v4().simple().to_string(),
        native_session,
        interrupted_episode,
        Some(execution.execution_nonce.clone()),
    );
    Ok(record(shared, channel, request).await?.operation)
}

pub(in crate::services::discord) async fn herdr_resume(
    shared: &SharedData,
    channel: ChannelId,
) -> Result<Option<EffortResume>, String> {
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(&shared.provider, channel);
    mailbox.v2_adopt_kept_file(&persistence, channel).await?;
    Ok(read(&mailbox).await?.and_then(|intent| {
        let retired_nonce = intent.cut.as_ref()?.herdr.clone()?;
        (!intent.cancelled).then(|| EffortResume {
            required: intent.pending().is_some(),
            operation: intent.operation,
            native_session: intent.native_session,
            retired_nonce,
        })
    }))
}

pub(super) async fn owner_takes(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> bool {
    use crate::services::discord::queue_io::input_owner::{ingress, origin::InputOrigin};
    ingress::execution(provider, channel.get()).owner_takes(InputOrigin::HttpStart)
        && matches!(ingress::adopt(shared, provider, channel).await, Ok(true))
}

pub(super) enum Step {
    Admitted { told: bool },
    Admitting { told: bool },
    Unproven(String),
    Cancelled,
    Refused(String),
}

pub(super) async fn cancel_pending(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    operation: &str,
) -> bool {
    match cancel(shared, channel, operation.to_owned()).await {
        Ok(cancelled) => cancelled,
        Err(error) => {
            tracing::warn!(channel_id = channel.get(), %error, "effort intent not cancelled");
            false
        }
    }
}
