use std::sync::Arc;

use sqlx::PgPool;

use super::HealthRegistry;
use crate::services::provider::ProviderKind;
use crate::services::routines::RoutineDiscordLogger;
use crate::services::routines::discord_port::RoutineBotHttpPort;

pub(crate) fn routine_bot_http_port(
    registry: Option<&HealthRegistry>,
) -> Option<&dyn RoutineBotHttpPort> {
    registry.map(|registry| registry as &dyn RoutineBotHttpPort)
}

pub(crate) async fn routine_target(
    pool: &PgPool,
    registry: Option<&HealthRegistry>,
    agent: Option<&str>,
    mode: Option<&str>,
    script_node: Option<&str>,
) -> anyhow::Result<Option<String>> {
    use crate::services::routines::provider_choice::{
        AgentProviderChannels, ProviderChoice, channel_snowflake,
    };
    let Some(agent) = agent.filter(|_| mode != Some("script")) else {
        return Ok(script_node.map(str::to_owned));
    };
    let Some(registry) = registry else {
        return Ok(None);
    };
    let channels = match AgentProviderChannels::load(pool, agent).await {
        Ok(channels) => channels,
        Err(error) => {
            tracing::warn!(%error, "routine placement channel unavailable");
            return Ok(None);
        }
    };
    let Some((route, channel)) = channels
        .route(agent, &ProviderChoice::default())
        .ok()
        .and_then(|route| channel_snowflake(&route.channel).map(|channel| (route, channel)))
    else {
        return Ok(None);
    };
    let Some(bot_hash) = routine_bot_hash(registry, &route.provider, channel).await else {
        return Ok(None);
    };
    let Some(gateway) = crate::services::discord::gateway_holder::registered_gateway_holder(
        pool,
        &bot_hash,
        route.provider.as_str(),
    )
    .await?
    else {
        return Ok(None);
    };
    Ok(
        crate::services::cluster::intake_router_hook::routine_execution_target(
            pool,
            route.provider.as_str(),
            &channel.to_string(),
            &gateway,
            mode != Some("channel"),
        )
        .await?,
    )
}

async fn routine_bot_hash(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel: u64,
) -> Option<String> {
    let bots = super::runtime_resolve::collect_provider_runtimes(registry, provider.as_str()).await;
    let mut bot = None;
    for (_, runtime) in &bots {
        let settings = runtime.settings.read().await;
        let candidate = settings.allowed_channel_ids.contains(&channel)
            || (bots.len() == 1 && settings.allowed_channel_ids.is_empty());
        if candidate && bot.replace(runtime).is_some() {
            return None;
        }
    }
    bot.map(|runtime| runtime.token_hash.clone())
}

pub(crate) fn build_routine_discord_logger(
    pool: Arc<PgPool>,
    registry: Option<Arc<HealthRegistry>>,
) -> RoutineDiscordLogger {
    let bot_http = registry.map(|registry| registry as Arc<dyn RoutineBotHttpPort>);
    RoutineDiscordLogger::new(pool, bot_http)
}
