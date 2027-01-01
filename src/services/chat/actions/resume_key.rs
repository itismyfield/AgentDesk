use std::sync::Arc;

use crate::domain::ids::ChannelId;

use crate::domain::provider::ProviderKind;
use crate::services::chat::adk_session;
#[cfg(unix)]
use crate::services::chat::session_locator;
use crate::services::chat::state::SharedData;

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
    use crate::services::session_host::{host_decision::HostDecision, thread_host::direct_relay};
    match host {
        HostDecision::Hosted { .. } => Some(key),
        HostDecision::Unconfigured if direct_relay(channel.get(), provider) => Some(key),
        _ => None,
    }
}

pub async fn resume_key(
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
