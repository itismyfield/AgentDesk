use poise::serenity_prelude::ChannelId;

use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::discord::SharedData;
use crate::services::turn_orchestrator::PendingQueueItem;
use crate::services::turn_orchestrator::effort_intent::{Cut, EffortRestart, Request};

pub async fn record(
    shared: &SharedData,
    channel: ChannelId,
    request: Request,
) -> Result<EffortRestart<PendingQueueItem>, String> {
    let generation = crate::services::discord::runtime_store::process_generation();
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(&shared.provider, channel);
    mailbox.v2_ensure_channel(&persistence, channel).await?;
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("owner not adopted")?;
            owner.prepare_effort(Some(request), channel.get(), generation)
        })
        .await
}

pub async fn record_herdr(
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
            herdr: Some(nonce.clone()),
        }),
    };
    Ok(record(shared, channel, request).await?.operation)
}
