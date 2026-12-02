use std::sync::Arc;

use crate::services::discord::SharedData;
pub(in crate::services::discord) use crate::services::discord::gateway_tenure::*;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

/// Boot catch-up; a provisional tenure runs it once more when it would settle.
pub(in crate::services::discord) async fn boot_catch_up(
    http: &Arc<poise::serenity_prelude::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    boot_catch_up_scoped(http, shared, provider, None).await;
}

#[cfg(unix)]
pub(in crate::services::discord) async fn boot_catch_up_for_channel(
    http: &Arc<poise::serenity_prelude::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) {
    boot_catch_up_scoped(http, shared, provider, Some(channel)).await;
}

async fn boot_catch_up_scoped(
    http: &Arc<poise::serenity_prelude::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    only: Option<ChannelId>,
) {
    match history_allowed(shared, provider, system_sample()).await {
        Ok(()) => scan(http, shared, provider, only).await,
        Err(Some(wait)) => {
            let Some(seq) = tenure_sequence(shared) else {
                return;
            };
            let (http, shared, provider) = (http.clone(), shared.clone(), provider.clone());
            crate::services::discord::task_supervisor::spawn_observed(
                "catch_up_after_provisional_tenure",
                async move {
                    tokio::time::sleep(wait).await;
                    let current = tenure_sequence(&shared);
                    let stopping = shared
                        .restart
                        .shutting_down
                        .load(std::sync::atomic::Ordering::Acquire);
                    if current == Some(seq) && !stopping {
                        scan(&http, &shared, &provider, only).await;
                    }
                },
            );
        }
        Err(None) => {}
    }
}

async fn scan(
    http: &Arc<poise::serenity_prelude::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    only: Option<ChannelId>,
) {
    match only {
        Some(channel) => {
            super::catch_up_missed_messages_for_channel(http, shared, provider, channel).await
        }
        None => super::catch_up_missed_messages(http, shared, provider).await,
    }
}
