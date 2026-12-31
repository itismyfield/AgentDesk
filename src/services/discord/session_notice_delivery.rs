use crate::domain::ids::ChannelId;

use super::{ProviderKind, outbound::send_gate, status::HealthRegistry};

pub async fn channel_provider(
    registry: &HealthRegistry,
    channel: ChannelId,
    hint: Option<&str>,
) -> Result<ProviderKind, String> {
    let parse = |s: &str| ProviderKind::from_str(s).filter(ProviderKind::is_supported);
    let parent = crate::services::channel_roles::config_projection::known_thread_parent(channel)
        .map(ChannelId::new)
        .unwrap_or(channel);
    let mut picked = hint
        .map(|s| parse(s).ok_or_else(|| format!("unsupported session notice provider: {s}")))
        .transpose()?;
    if picked.is_none() {
        let entries = registry.provider_entries_snapshot().await;
        if let Some(pool) = entries.iter().find_map(|e| e.shared.pg_pool.as_ref()) {
            for id in [channel, parent] {
                if let Some((p, _)) = crate::db::agents::channel_selection(pool, id.get())
                    .await
                    .map_err(|e| e.to_string())?
                {
                    picked = Some(p);
                    break;
                }
            }
        }
        picked = picked.or_else(|| super::settings::direct_role_binding(parent, None)?.provider);
        if picked.is_none() {
            for e in entries {
                if let Some(p) = parse(&e.name)
                    && e.shared
                        .settings
                        .read()
                        .await
                        .allowed_channel_ids
                        .contains(&parent.get())
                    && picked.replace(p.clone()).is_some_and(|old| old != p)
                {
                    return Err(format!(
                        "session notice requires one channel provider on {channel}; found multiple"
                    ));
                }
            }
        }
    }
    let provider = picked.ok_or_else(|| {
        format!("session notice requires one channel provider on {channel}; found 0")
    })?;
    send_gate::provider_http(registry, &provider, channel).await?;
    Ok(provider)
}

#[cfg(any(test, feature = "test-support"))]
pub async fn register_test_provider(
    registry: &super::status::HealthRegistry,
    provider: &str,
    channel: u64,
    http: std::sync::Arc<poise::serenity_prelude::Http>,
    pg: sqlx::PgPool,
) -> super::state::test_rest::Guard {
    let shared = super::discord_fixture::make_shared_data_for_tests_with_storage(Some(pg));
    shared.settings.write().await.allowed_channel_ids = vec![channel];
    registry.register(provider.to_string(), shared).await;
    super::state::test_rest::install(http)
}
