use std::sync::Arc;

pub(in crate::services::discord) use crate::services::discord::gateway_tenure::*;
use crate::services::discord::{ChannelId, SharedData};
use crate::services::provider::ProviderKind;

/// Boot catch-up; a provisional tenure runs it once more when it would settle.
pub(in crate::services::discord) async fn boot_catch_up(
    http: &Arc<poise::serenity_prelude::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    register_candidates: fn(&SharedData, &ProviderKind, Vec<ChannelId>),
) {
    super::boot_catch_up(http, shared, provider, register_candidates).await;
}
