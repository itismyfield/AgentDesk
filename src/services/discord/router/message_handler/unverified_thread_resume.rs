use super::super::super::SharedData;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::discord::previous_provider_session::{self, Selection};
use std::sync::Arc;

pub(in crate::services::discord) const REASON: &str = "thread_unverified_provider_session";

pub(in crate::services::discord) struct Selected<'a> {
    pub session_id: &'a mut Option<String>,
    pub memento_context_loaded: &'a mut bool,
    pub reason: &'a mut &'static str,
}

pub(in crate::services::discord) type Target<'a> = (Option<&'a str>, Option<&'a str>);

#[cfg(unix)]
async fn replaces(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    (_, session_key): Target<'_>,
    native: &str,
) -> bool {
    use crate::services::tui_o::cutover::claude_thread::cold_resume_unverified;
    use crate::services::turn_host::{TurnHost, for_observation};
    matches!(provider, ProviderKind::Claude)
        && cold_resume_unverified(channel, native)
        && matches!(
            for_observation(shared.pg_pool.as_ref(), provider, channel, session_key).await,
            TurnHost::Hosted(plan) if plan.child_fresh(channel)
        )
}

#[cfg(not(unix))]
async fn replaces(_: &SharedData, _: &ProviderKind, _: u64, _: Target<'_>, _: &str) -> bool {
    false
}

pub(in crate::services::discord) async fn apply(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    target: Target<'_>,
    selected: Selected<'_>,
) {
    let Some(native) = selected.session_id.as_deref() else {
        return;
    };
    if !replaces(shared, provider, channel_id.get(), target, native).await {
        return;
    }
    let selection = Selection {
        key: target.1,
        session_id: Some(native),
        logical: target.0,
        ..Default::default()
    };
    previous_provider_session::record_resume_failure(shared, provider, channel_id, selection).await;
    let replaced = selected.session_id.take().unwrap_or_default();
    if let Some(session) = shared.core.lock().await.sessions.get_mut(&channel_id) {
        session.restore_provider_session(None);
    }
    crate::services::discord::thread_api::archive_replaced_session(
        &shared.http,
        provider,
        channel_id,
        (Some(&replaced), None),
        None,
    );
    *selected.memento_context_loaded = false;
    *selected.reason = REASON;
    #[cfg(unix)]
    crate::services::claude::fresh_notice::announce_unverified(
        shared.pg_pool.as_ref(),
        channel_id.get(),
        &replaced,
    )
    .await;
    #[cfg(not(unix))]
    drop(replaced);
}

#[cfg(all(test, unix))]
#[path = "unverified_thread_resume_tests.rs"]
pub(super) mod tests;
