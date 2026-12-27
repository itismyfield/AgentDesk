use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, Http};

use super::{ProviderKind, health::HealthRegistry, session_notice};

pub(crate) async fn channel_provider(
    registry: &HealthRegistry,
    channel: ChannelId,
    hint: Option<&str>,
) -> Result<ProviderKind, String> {
    let supported = |name: &str| ProviderKind::from_str(name).filter(ProviderKind::is_supported);
    let provider = if let Some(hint) = hint {
        supported(hint).ok_or_else(|| format!("unsupported session notice provider: {hint}"))?
    } else {
        let mut owners = Vec::new();
        for entry in registry.provider_entries_snapshot().await {
            let Some(provider) = supported(&entry.name) else {
                continue;
            };
            let settings = entry.shared.settings.read().await.clone();
            if !settings.allowed_channel_ids.contains(&channel.get()) {
                let Some(ctx) = entry.shared.http.cached_serenity_ctx.get() else {
                    continue;
                };
                if !super::provider_handles_channel(ctx, &provider, &settings, channel).await {
                    continue;
                }
            }
            if !owners.contains(&provider) {
                owners.push(provider);
            }
        }
        if owners.len() != 1 {
            return Err(format!(
                "session notice requires one channel provider on {channel}; found {}",
                owners.len()
            ));
        }
        owners.remove(0)
    };
    session_notice::provider_http(registry, &provider, channel).await?;
    Ok(provider)
}

impl session_notice::ChannelRuntimeHttp for HealthRegistry {
    async fn channel_runtime_http(
        &self,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> Option<Option<Arc<Http>>> {
        let shared = self
            .shared_for_provider_on_channel(provider, channel)
            .await?;
        Some(shared.serenity_http_or_token_fallback())
    }
}

#[cfg(test)]
pub(crate) async fn register_test_provider(
    registry: &super::health::HealthRegistry,
    provider: &str,
    channel: u64,
    http: std::sync::Arc<poise::serenity_prelude::Http>,
    pg: sqlx::PgPool,
) -> super::shared_state::test_rest::Guard {
    let shared = super::make_shared_data_for_tests_with_storage(Some(pg));
    shared.settings.write().await.allowed_channel_ids = vec![channel];
    registry.register(provider.to_string(), shared).await;
    super::shared_state::test_rest::install(http)
}
