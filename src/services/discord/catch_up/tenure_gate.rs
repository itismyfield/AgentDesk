use std::sync::Arc;

use crate::services::discord::SharedData;
pub(in crate::services::discord) use crate::services::discord::gateway_tenure::*;
use crate::services::provider::ProviderKind;

/// Boot catch-up; a provisional tenure runs it once more when it would settle.
pub(in crate::services::discord) async fn boot_catch_up<R: Future>(
    http: &Arc<poise::serenity_prelude::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    register_candidates: super::RegisterCandidates,
    restore: R,
) -> R::Output {
    let api = super::SerenityCatchUpDiscordApi { http };
    super::boot_catch_up_with_api(http, shared, provider, register_candidates, &api, restore).await
}
