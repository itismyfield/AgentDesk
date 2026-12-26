use std::collections::HashMap;
use std::sync::Arc;

use crate::domain::provider::ProviderKind;
pub(in crate::services::discord) use crate::services::discord::gateway_tenure::*;
use crate::services::discord::{ChannelId, SharedData};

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
