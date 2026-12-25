use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::services::codex::herdr_turn::restart_intent::EffortResume;
use crate::services::discord::SharedData;
pub(in crate::services::discord) use crate::services::discord::queue_io::resume_intent::{
    record, record_herdr,
};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::effort_intent::EffortRestart;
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
