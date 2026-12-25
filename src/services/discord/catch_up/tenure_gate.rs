use std::collections::HashMap;
use std::sync::Arc;

pub(in crate::services::discord) use crate::services::discord::gateway_tenure::*;
use crate::services::discord::{ChannelId, SharedData};
use crate::services::provider::ProviderKind;

/// Boot catch-up; a provisional tenure runs it once more when it would settle.
pub(in crate::services::discord) async fn boot_catch_up<R: Future>(
    http: &Arc<poise::serenity_prelude::Http>,
    gateway: &poise::serenity_prelude::Cache,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    register_candidates: fn(&SharedData, &ProviderKind, HashMap<ChannelId, bool>),
    restore: R,
) -> R::Output {
    super::boot_catch_up(
        http,
        gateway,
        shared,
        provider,
        register_candidates,
        restore,
    )
    .await
}
