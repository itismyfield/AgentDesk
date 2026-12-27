use poise::serenity_prelude::ChannelId;

use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::discord::SharedData;
use crate::domain::host_observation::EffortResume;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};
use crate::services::turn_orchestrator::effort_intent::{Cut, EffortRestart, Request};

pub async fn record(
    shared: &SharedData,
    channel: ChannelId,
    request: Request,
) -> Result<EffortRestart<PendingQueueItem>, String> {
    let generation = crate::services::discord::runtime_store::process_generation();
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(&shared.provider);
    mailbox.v2_ensure_channel(&persistence, channel).await?;
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("owner not adopted")?;
            owner.prepare_effort(Some(request), channel.get(), generation)
        })
        .await
}

pub async fn record_hosted(
    shared: &SharedData,
    channel: ChannelId,
    execution: &HostedExecution,
    native_session: String,
    interrupted_episode: Option<String>,
) -> Result<String, String> {
    let nonce = &execution.execution_nonce;
    let request = Request {
        operation: uuid::Uuid::new_v4().simple().to_string(),
        native_session,
        interrupted_episode,
        desired_revision: chrono::Utc::now().timestamp_millis().max(0) as u64,
        ready: false,
        cut: Some(Cut {
            tmux: execution.owner.logical_key.clone(),
            bind_nonce: Some(nonce.clone()),
            hosted: Some(nonce.clone()),
        }),
    };
    Ok(record(shared, channel, request).await?.operation)
}

pub type Intent = EffortRestart<PendingQueueItem>;

pub async fn stored(shared: &SharedData, channel: ChannelId) -> Option<Intent> {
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

pub async fn cancel(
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

pub async fn hosted_resume(
    shared: &SharedData,
    channel: ChannelId,
) -> Result<Option<EffortResume>, String> {
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(&shared.provider);
    mailbox.v2_adopt_kept_file(&persistence, channel).await?;
    Ok(read(&mailbox).await?.and_then(|intent| {
        let retired_nonce = intent.cut.as_ref()?.hosted.clone()?;
        (!intent.cancelled).then(|| EffortResume {
            original: None,
            required: intent.pending().is_some(),
            operation: intent.operation,
            native_session: intent.native_session,
            retired_nonce,
        })
    }))
}
