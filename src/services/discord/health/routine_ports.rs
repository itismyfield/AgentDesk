use std::sync::Arc;

use futures::future::BoxFuture;
use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use super::{HealthRegistry, resolve_bot_http};
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::routines::RoutineDiscordLogger;
use crate::services::routines::discord_port::{
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget,
};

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

impl RoutineBotHttpPort for HealthRegistry {
    fn resolve<'a>(&'a self, bot: &'a str) -> BoxFuture<'a, RoutineBotHttpResult> {
        Box::pin(resolve_bot_http(self, bot))
    }

    fn input_target<'a>(
        &'a self,
        provider: &'a str,
        parent_channel_id: u64,
        thread: bool,
    ) -> BoxFuture<'a, anyhow::Result<RoutineInputTarget>> {
        Box::pin(async move {
            let kind = ProviderKind::from_str(provider)
                .ok_or_else(|| anyhow::anyhow!("unknown routine channel provider"))?;
            let owner = super::runtime_resolve::resolve_direct_channel_shared(
                self,
                ChannelId::new(parent_channel_id),
                &kind,
            )
            .await
            .map_err(anyhow::Error::msg)?;
            let thread_http = if thread {
                let http = owner
                    .serenity_http_or_token_fallback()
                    .ok_or_else(|| anyhow::anyhow!("routine thread parent unavailable"))?;
                let parent = ChannelId::new(parent_channel_id);
                let name =
                    crate::services::discord::session_runtime::resolve_channel_name(&http, parent)
                        .await?;
                if !crate::services::discord::agentdesk_config::thread_inheritance_enabled(
                    parent,
                    name.as_deref(),
                ) {
                    anyhow::bail!("routine thread does not inherit the parent channel policy");
                }
                Some(http)
            } else {
                None
            };
            let mention = owner_mention(&owner, parent_channel_id).await?;
            Ok(RoutineInputTarget {
                mention,
                thread_http,
            })
        })
    }
}

async fn owner_mention(owner: &SharedData, parent_channel_id: u64) -> anyhow::Result<Option<u64>> {
    if !owner
        .settings
        .read()
        .await
        .require_mention_channel_ids
        .contains(&parent_channel_id)
    {
        return Ok(None);
    }
    if let Some(ctx) = owner.http.cached_serenity_ctx.get() {
        let id = ctx.cache.current_user().id.get();
        if id != 0 {
            return Ok(Some(id));
        }
    }
    let http = owner
        .serenity_http_or_token_fallback()
        .ok_or_else(|| anyhow::anyhow!("channel owner Discord identity unavailable"))?;
    Ok(Some(http.get_current_user().await?.id.get()))
}

pub(crate) fn build_routine_discord_logger(
    pool: Arc<PgPool>,
    registry: Option<Arc<HealthRegistry>>,
) -> RoutineDiscordLogger {
    let bot_http = registry.map(|registry| registry as Arc<dyn RoutineBotHttpPort>);
    RoutineDiscordLogger::new(pool, bot_http)
}
