use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::domain::provider::ProviderKind;
use crate::services::discord::SharedData;
use crate::services::discord::queue_io::resume_intent::cancel;

pub(super) async fn owner_takes(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> bool {
    use crate::services::discord::queue_io::input_owner::{ingress, origin::Execution};
    ingress::execution(provider, channel.get()) == Execution::LocalTui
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
