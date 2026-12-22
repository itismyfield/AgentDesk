use std::sync::{Arc, atomic::Ordering};

use anyhow::{Context, Result, anyhow, bail};

use futures::future::BoxFuture;
use poise::serenity_prelude::{ChannelId, Http};
use sqlx::PgPool;

use super::{HealthRegistry, ThreadTurnRuntime, headless_turn::HttpStart, resolve_bot_http};
use crate::services::discord::SharedData;
use crate::services::discord::http::dispatch_untrusted_channel_text;
use crate::services::discord::settings::validate_bot_channel_routing;
use crate::services::provider::ProviderKind;
use crate::services::routines::RoutineDiscordLogger;
use crate::services::routines::discord_port::{
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget, RoutineTurnStartOutcome,
    RoutineTurnStartRequest, RoutineTurnStartStatus,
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
    ) -> BoxFuture<'a, Result<RoutineInputTarget>> {
        Box::pin(async move {
            let kind = ProviderKind::from_str(provider)
                .ok_or_else(|| anyhow!("unknown routine channel provider"))?;
            if parent_channel_id == 0 {
                bail!("invalid routine input channel");
            }
            let parent = ChannelId::new(parent_channel_id);
            let owner = super::runtime_resolve::resolve_direct_channel_shared(self, parent, &kind)
                .await
                .map_err(anyhow::Error::msg)?;
            let owner_http = ready_http(&owner)?;
            if crate::config::remote_agents::blocks_local(parent_channel_id, None) {
                bail!(crate::config::remote_agents::LOCAL_BLOCKED);
            }
            let name = if thread {
                let name = crate::services::discord::session_runtime::resolve_channel_name(
                    &owner_http,
                    parent,
                )
                .await?;
                if !crate::services::discord::agentdesk_config::thread_inheritance_enabled(
                    parent,
                    name.as_deref(),
                ) {
                    bail!("routine thread does not inherit the parent channel policy");
                }
                name
            } else {
                owner
                    .core
                    .lock()
                    .await
                    .sessions
                    .get(&parent)
                    .and_then(|session| session.channel_name.clone())
                    .or_else(|| {
                        crate::services::discord::adk_session::registered_channel_fallback_name(
                            parent, &kind,
                        )
                    })
            };
            let settings = owner.settings.read().await;
            if owner.provider != kind || settings.provider != kind {
                bail!("routine target provider differs from channel binding");
            }
            validate_bot_channel_routing(&settings, &kind, parent, name.as_deref(), false)
                .map_err(|error| anyhow!("routine bot cannot route this channel: {error:?}"))?;
            Ok(RoutineInputTarget { owner_http })
        })
    }

    fn post_notice<'a>(
        &'a self,
        target: &'a RoutineInputTarget,
        channel: u64,
        content: String,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            if channel == 0 {
                bail!("invalid routine notice channel");
            }
            let message = dispatch_untrusted_channel_text(
                &target.owner_http,
                ChannelId::new(channel),
                content,
            )
            .await
            .map_err(crate::services::discord::http::classify_discord_post_error)
            .map_err(|error| anyhow!("{error}"))?;
            Ok(message.id.get())
        })
    }

    fn start_agent_turn<'a>(
        &'a self,
        target: &'a RoutineInputTarget,
        request: RoutineTurnStartRequest,
    ) -> BoxFuture<'a, Result<RoutineTurnStartOutcome>> {
        Box::pin(start_routine_turn(self, target, request))
    }
}

fn ready_http(owner: &SharedData) -> Result<Arc<Http>> {
    if !owner.restart.reconcile_done.load(Ordering::Acquire)
        || owner.restart.restart_pending.load(Ordering::Acquire)
    {
        bail!("routine channel owner is not reconciled");
    }
    owner
        .pg_pool
        .as_ref()
        .context("routine channel owner database unavailable")?;
    owner
        .http
        .cached_bot_token
        .get()
        .filter(|token| !token.is_empty())
        .context("routine channel owner token unavailable")?;
    let context = owner
        .http
        .cached_serenity_ctx
        .get()
        .context("routine channel owner context unavailable")?;
    Ok(context.http.clone())
}

async fn start_routine_turn(
    registry: &HealthRegistry,
    target: &RoutineInputTarget,
    request: RoutineTurnStartRequest,
) -> Result<RoutineTurnStartOutcome> {
    if request.channel_id == 0 || request.parent_channel_id == 0 {
        bail!("invalid routine input channel");
    }
    let parent = ChannelId::new(request.parent_channel_id);
    let channel = ChannelId::new(request.channel_id);
    let provider = ProviderKind::from_str(&request.provider)
        .ok_or_else(|| anyhow!("unknown routine channel provider"))?;
    let thread = if channel != parent {
        let prepare = async {
            let (observed, mut thread) =
                ThreadTurnRuntime::read(registry, parent, &provider, channel)
                    .await
                    .map_err(anyhow::Error::msg)?;
            if observed != Some(parent.get())
                || thread.archived_or_locked
                || !Arc::ptr_eq(&ready_http(&thread.shared)?, &target.owner_http)
            {
                bail!("routine thread ownership could not be verified");
            }
            if thread.start_allowed().await != Ok(true) {
                bail!("routine thread start not permitted");
            }
            thread
                .wait_start_ready()
                .await
                .map_err(anyhow::Error::msg)?;
            Ok(thread)
        };
        Some(
            tokio::time::timeout(std::time::Duration::from_secs(5), prepare)
                .await
                .context("routine thread readiness timed out")??,
        )
    } else {
        None
    };
    let start = HttpStart::prepare(
        registry,
        channel,
        &provider,
        thread,
        None,
        Some(RoutineTurnStartRequest::SOURCE.to_owned()),
        Some(request.metadata()),
    )
    .await?;
    let shared = start.shared();
    if !Arc::ptr_eq(&ready_http(shared)?, &target.owner_http) {
        bail!("routine channel owner changed before start");
    }
    let pool = shared
        .pg_pool
        .as_ref()
        .context("routine channel owner database unavailable")?;
    let (turn_id, status) = match start
        .previous(pool, &request.origin_id)
        .await
        .map_err(anyhow::Error::msg)?
    {
        Some((turn_id, status)) => (turn_id, status),
        None => {
            let outcome = start
                .preserving_prompt_whitespace()
                .start_after_ready(request.prompt, async {
                    request.admission.check().await.map_err(|error| {
                        crate::services::discord::router::HeadlessTurnStartError::Conflict(
                            error.to_string(),
                        )
                    })
                })
                .await?;
            (outcome.turn_id, outcome.status.as_str())
        }
    };
    let status = match status {
        "started" => RoutineTurnStartStatus::Started,
        "accepted" => RoutineTurnStartStatus::Accepted,
        "queued" => RoutineTurnStartStatus::Queued,
        "injected" => RoutineTurnStartStatus::Injected,
        status => bail!("routine turn was not accepted: {status}"),
    };
    Ok(RoutineTurnStartOutcome { turn_id, status })
}

pub(crate) fn build_routine_discord_logger(
    pool: Arc<PgPool>,
    registry: Option<Arc<HealthRegistry>>,
) -> RoutineDiscordLogger {
    let bot_http = registry.map(|registry| registry as Arc<dyn RoutineBotHttpPort>);
    RoutineDiscordLogger::new(pool, bot_http)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;

    #[tokio::test]
    async fn routine_notice_wire_uses_owner_http_without_embeds_or_mentions() {
        let owner = MockDiscord::start().await;
        let utility = MockDiscord::start().await;
        let registry = HealthRegistry::new();
        registry
            .register_http("announce".to_owned(), utility.http.clone())
            .await;
        let target = RoutineInputTarget {
            owner_http: owner.http.clone(),
        };
        let text = crate::domain::outbound::alert_origin::prepend_inline_operational_alert_origin(
            "-# ⏰ 루틴 test 프롬프트
<@42> @everyone https://example.com",
        );
        assert_eq!(
            registry
                .post_notice(&target, 321, text.clone())
                .await
                .unwrap(),
            900_001
        );
        assert!(utility.requests_for(321).is_empty());
        let calls = owner.requests_for(321);
        let [request] = calls.as_slice() else {
            panic!("expected one POST, got {calls:?}");
        };
        let (head, body) = request.split_once(" {").unwrap();
        assert!(head.starts_with("POST "));
        let payload: serde_json::Value = serde_json::from_str(&format!("{{{body}")).unwrap();
        assert_eq!(payload["content"], text);
        assert_eq!(payload["allowed_mentions"]["parse"], serde_json::json!([]));
        assert_eq!(payload["allowed_mentions"]["replied_user"], false);
        let suppress = poise::serenity_prelude::MessageFlags::SUPPRESS_EMBEDS.bits() as u64;
        assert_ne!(payload["flags"].as_u64().unwrap() & suppress, 0);
    }
}
