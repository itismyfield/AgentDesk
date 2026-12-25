use std::sync::{Arc, atomic::Ordering};

use sqlx::PgPool;

use super::{HealthRegistry, SharedData};
use crate::services::cluster::node_registry::ClusterRuntime;
use crate::services::provider::ProviderKind;
use crate::services::routines::RoutineDiscordLogger;
use crate::services::routines::discord_port::RoutineBotHttpPort;
use crate::services::routines::provider_choice::ProviderChoice;

pub(crate) fn routine_bot_http_port(
    registry: Option<&HealthRegistry>,
) -> Option<&dyn RoutineBotHttpPort> {
    registry.map(|registry| registry as &dyn RoutineBotHttpPort)
}

pub(super) fn owner_reconciled(owner: &SharedData) -> bool {
    owner.restart.reconcile_done.load(Ordering::Acquire)
        && !owner.restart.restart_pending.load(Ordering::Acquire)
}

pub(crate) enum RoutineTarget {
    CallerDefault,
    Node(String),
    Unavailable(&'static str),
}

pub(crate) async fn routine_target(
    pool: &PgPool,
    registry: Option<&HealthRegistry>,
    agent: Option<&str>,
    mode: Option<&str>,
    choice: &ProviderChoice,
) -> anyhow::Result<RoutineTarget> {
    resolve_routine_target(pool, registry, agent, mode, choice, None).await
}

pub(crate) async fn scheduled_routine_target(
    pool: &PgPool,
    registry: Option<&HealthRegistry>,
    agent: Option<&str>,
    mode: Option<&str>,
    choice: &ProviderChoice,
    claimant: &ClusterRuntime,
) -> anyhow::Result<RoutineTarget> {
    resolve_routine_target(pool, registry, agent, mode, choice, Some(claimant)).await
}

async fn resolve_routine_target(
    pool: &PgPool,
    registry: Option<&HealthRegistry>,
    agent: Option<&str>,
    mode: Option<&str>,
    choice: &ProviderChoice,
    claimant: Option<&ClusterRuntime>,
) -> anyhow::Result<RoutineTarget> {
    use crate::services::routines::provider_choice::{AgentProviderChannels, channel_snowflake};
    let Some(agent) = agent.filter(|_| mode != Some("script")) else {
        return Ok(RoutineTarget::CallerDefault);
    };
    let Some(registry) = registry else {
        return Ok(RoutineTarget::Unavailable("registry_unavailable"));
    };
    let channels = match AgentProviderChannels::load(pool, agent).await {
        Ok(channels) => channels,
        Err(error) => {
            tracing::warn!(%error, "routine placement channel unavailable");
            return Ok(RoutineTarget::Unavailable("agent_channels_unavailable"));
        }
    };
    let Some((route, channel)) = channels
        .route(agent, choice)
        .ok()
        .and_then(|route| channel_snowflake(&route.channel).map(|channel| (route, channel)))
    else {
        return Ok(RoutineTarget::Unavailable("agent_channel_unresolved"));
    };
    let placement = || placed_channel(pool, registry, &route.provider, channel, mode);
    let Some(claimant) = claimant else {
        return placement().await;
    };
    if claimant.is_clustered() {
        let target = placement().await?;
        if !matches!(&target, RoutineTarget::Node(node) if node == claimant.instance_id()) {
            return Ok(target);
        }
    }
    let owner = super::runtime_resolve::resolve_direct_channel_shared(
        registry,
        poise::serenity_prelude::ChannelId::new(channel),
        &route.provider,
    )
    .await;
    Ok(match owner {
        Ok(owner) if owner_reconciled(&owner) => {
            RoutineTarget::Node(claimant.instance_id().to_owned())
        }
        Ok(_) => RoutineTarget::Unavailable("channel_owner_not_reconciled"),
        Err(_) => RoutineTarget::Unavailable("bot_unresolved"),
    })
}

async fn placed_channel(
    pool: &PgPool,
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel: u64,
    mode: Option<&str>,
) -> anyhow::Result<RoutineTarget> {
    let Some(bot_hash) = routine_bot_hash(registry, provider, channel).await else {
        return Ok(RoutineTarget::Unavailable("bot_unresolved"));
    };
    let Some(gateway) = crate::services::discord::gateway_holder::registered_gateway_holder(
        pool,
        &bot_hash,
        provider.as_str(),
    )
    .await?
    else {
        return Ok(RoutineTarget::Unavailable("gateway_unavailable"));
    };
    let target = crate::services::cluster::intake_router_hook::routine_execution_target(
        pool,
        provider.as_str(),
        &channel.to_string(),
        &gateway,
        mode != Some("channel"),
    )
    .await?;
    Ok(target.map_or(
        RoutineTarget::Unavailable("execution_target_unavailable"),
        RoutineTarget::Node,
    ))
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
