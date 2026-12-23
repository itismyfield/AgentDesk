use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::adk_session;
#[cfg(unix)]
use crate::services::discord::session_locator;
use crate::services::discord::shared_data::SharedData;
use crate::services::provider::ProviderKind;

#[cfg(unix)]
async fn hosted_resume_key(
    shared: &SharedData,
    channel: ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    let pool = shared.pg_pool.as_ref()?;
    let (_, key) = session_locator::current_row(pool, &shared.token_hash, provider, channel.get())
        .await
        .ok()??;
    let host = crate::services::session_host::host_decision::host_decision_for_key(
        Some(pool),
        &key,
        Some(provider),
        channel.get(),
    )
    .await;
    host.is_herdr().then_some(key)
}

pub(super) async fn resume_key(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    let session_key = adk_session::build_adk_session_key(shared, channel_id, provider, None).await;
    #[cfg(unix)]
    let session_key = match session_key {
        Some(key) => Some(key),
        None => hosted_resume_key(shared, channel_id, provider).await,
    };
    session_key
}
