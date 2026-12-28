use std::future::Future;
use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, Http};

use crate::domain::bot_role::UtilityBotRole;
use crate::domain::provider::ProviderKind;

pub trait ChannelRuntimeHttp {
    fn channel_runtime_http(
        &self,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> impl Future<Output = Option<Option<Arc<Http>>>> + Send;
}

pub async fn provider_http(
    registry: &impl ChannelRuntimeHttp,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Arc<Http>, String> {
    let shared = registry
        .channel_runtime_http(provider, channel)
        .await
        .ok_or_else(|| {
            format!(
                "channel provider runtime unavailable or ambiguous: {} on {channel}",
                provider.as_str()
            )
        })?;
    shared.ok_or_else(|| "channel provider credentials unavailable".to_string())
}

pub async fn resolve_bot_http<F>(
    bot: &str,
    utility_lookup: impl FnOnce(UtilityBotRole) -> F,
    provider_lookup: impl Future<Output = Option<Arc<Http>>>,
) -> Result<Arc<Http>, (&'static str, String)>
where
    F: Future<Output = Option<Arc<Http>>>,
{
    if let Some(role) = UtilityBotRole::from_alias(bot) {
        return resolve_utility_bot_http(role, utility_lookup(role)).await;
    }

    provider_lookup.await.ok_or_else(|| {
        (
            "400 Bad Request",
            [r#"{"ok":false,"error":"unknown bot: "#, bot, r#""}"#].concat(),
        )
    })
}

pub async fn resolve_utility_bot_http(
    role: UtilityBotRole,
    lookup: impl Future<Output = Option<Arc<Http>>>,
) -> Result<Arc<Http>, (&'static str, String)> {
    match lookup.await {
        Some(http) => Ok(http),
        None => Err((
            "503 Service Unavailable",
            [
                r#"{"ok":false,"error":""#,
                role.alias(),
                " bot not configured (missing ",
                role.credential_label(),
                r#")"}"#,
            ]
            .concat(),
        )),
    }
}
