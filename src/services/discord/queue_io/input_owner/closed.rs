use std::sync::Arc;

use crate::domain::ids::ChannelId;

use crate::domain::provider::ProviderKind;
use crate::services::discord::SharedData;

pub async fn owned(shared: &SharedData, channel: ChannelId) -> bool {
    super::ingress::installed(&shared.mailbox(channel)).await == Ok(true)
}

pub async fn wake_waiting_owner(shared: &Arc<SharedData>, channel: ChannelId) {
    let Some(mailbox) = shared.mailbox_peek(channel) else {
        return;
    };
    let waiting = mailbox.v2_request(|slot| {
        Ok(slot
            .as_ref()
            .is_some_and(|owner| !owner.snapshot.items.is_empty()))
    });
    if waiting.await == Ok(true) {
        crate::services::discord::router::message_handler::provider_dispatch::owner_wake(
            shared, channel,
        );
    }
}

pub fn closed(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    reason: &'static str,
) {
    crate::services::discord::queue_io::schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        channel,
        reason,
    );
}
