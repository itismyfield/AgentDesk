use std::sync::Arc;

use sqlx::PgPool;

pub use super::super::shared_state::RoutineOwner;
use super::super::shared_state::ThreadOpen;
use super::{HealthRegistry, SharedData};
use super::{HttpStart, ThreadTurnRuntime};
use crate::db::postgres::PooledAdvisoryLock;
use crate::domain::decision_options::Recipient;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::adk_session::registered_channel_fallback_name;
use crate::services::chat::agentdesk_config::thread_inheritance_enabled;
use crate::services::chat::input::HeadlessTurnStartError;
use crate::services::chat::recovery::boot::owner_execution::claim_routine;
impl RoutineOwner {
    fn owns(self, target: &RoutineInputTarget) -> bool {
        target.owns(self.owner)
    }
}
use crate::services::chat::session_runtime::resolve_channel_name;
use crate::services::routines::RoutineDiscordLogger;
use crate::services::routines::discord_port::{
    RoutineAiRequest, RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget, RoutineNotice,
    RoutineTurnStartOutcome, RoutineTurnStartRequest, RoutineTurnStartStatus,
};
use crate::services::routines::provider_choice::{ProviderChoice, RunAi, RunAiMode};
use crate::services::routines::store::{INPUT_LOCK, bind_run_turn};
use crate::services::turn_orchestrator::QueuedCancelTarget;
use anyhow::{Context, Result, anyhow, bail};
use futures::future::BoxFuture;

pub fn routine_bot_http_port(registry: Option<&HealthRegistry>) -> Option<&dyn RoutineBotHttpPort> {
    registry.map(|registry| registry as &dyn RoutineBotHttpPort)
}

pub enum RoutineTarget {
    CallerDefault,
    Node(String),
    Unavailable(&'static str),
}

pub async fn routine_target(
    pool: &PgPool,
    registry: Option<&HealthRegistry>,
    agent: Option<&str>,
    mode: Option<&str>,
    choice: &ProviderChoice,
) -> anyhow::Result<RoutineTarget> {
    resolve_routine_target(pool, registry, agent, mode, choice, None).await
}

pub async fn scheduled_routine_target(
    pool: &PgPool,
    registry: Option<&HealthRegistry>,
    agent: Option<&str>,
    mode: Option<&str>,
    choice: &ProviderChoice,
    claimant: (&str, bool),
) -> anyhow::Result<RoutineTarget> {
    resolve_routine_target(pool, registry, agent, mode, choice, Some(claimant)).await
}

async fn resolve_routine_target(
    pool: &PgPool,
    registry: Option<&HealthRegistry>,
    agent: Option<&str>,
    mode: Option<&str>,
    choice: &ProviderChoice,
    claimant: Option<(&str, bool)>,
) -> anyhow::Result<RoutineTarget> {
    use crate::services::routines::provider_choice::{
        AgentProviderChannels, RunPick, channel_snowflake,
    };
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
        .run_route(pool, agent, choice, None)
        .await
        .ok()
        .and_then(|route| channel_snowflake(&route.channel).map(|channel| (route, channel)))
    else {
        return Ok(RoutineTarget::Unavailable("agent_channel_unresolved"));
    };
    let others = crate::domain::provider::provider_catalog()
        .iter()
        .filter_map(|entry| entry.kind())
        .filter(|provider| {
            *provider != route.provider
                && route.pick
                    == RunPick::Auto {
                        same_provider_only: false,
                    }
        });
    let usual = provider_target(pool, registry, &route.provider, channel, mode, claimant).await?;
    if matches!(usual, RoutineTarget::Unavailable(_)) {
        for other in others {
            let target = provider_target(pool, registry, &other, channel, mode, claimant).await?;
            if !matches!(target, RoutineTarget::Unavailable(_)) {
                return Ok(target);
            }
        }
    }
    Ok(usual)
}

async fn provider_target(
    pool: &PgPool,
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel: u64,
    mode: Option<&str>,
    claimant: Option<(&str, bool)>,
) -> anyhow::Result<RoutineTarget> {
    let placement = || placed_channel(pool, registry, provider, channel, mode);
    let Some((instance, clustered)) = claimant else {
        return placement().await;
    };
    if clustered {
        let target = placement().await?;
        if !matches!(&target, RoutineTarget::Node(node) if node == instance) {
            return Ok(target);
        }
    }
    let channel = ChannelId::new(channel);
    let owner =
        super::runtime_resolve::resolve_direct_channel_shared(registry, channel, provider).await;
    Ok(match owner {
        Ok(owner) if owner.live_input_ready(channel) => RoutineTarget::Node(instance.to_owned()),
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
    let id = ChannelId::new(channel);
    let Ok(bot) = registry.runtime_for_new_input(provider, id).await else {
        return Ok(RoutineTarget::Unavailable("bot_unresolved"));
    };
    let Some(gateway) = crate::services::chat::gateway_holder::registered_gateway_holder(
        pool,
        &bot.token_hash,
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

pub fn build_routine_discord_logger(
    pool: Arc<PgPool>,
    registry: Option<Arc<HealthRegistry>>,
) -> RoutineDiscordLogger {
    let bot_http = registry.map(|registry| registry as Arc<dyn RoutineBotHttpPort>);
    RoutineDiscordLogger::new(pool, bot_http)
}

impl RoutineBotHttpPort for HealthRegistry {
    fn decision_recipient<'a>(
        &'a self,
        provider: &'a str,
        channel: u64,
        recipient: &'a Recipient,
    ) -> BoxFuture<'a, Result<Recipient>> {
        Box::pin(async move {
            let provider = ProviderKind::from_str(provider)
                .ok_or_else(|| anyhow!("decision_bot_unavailable"))?;
            if channel == 0 {
                bail!("decision_bot_unavailable");
            }
            let bot = self
                .shared_for_provider_on_channel(&provider, ChannelId::new(channel))
                .await
                .ok_or_else(|| anyhow!("decision_bot_unavailable"))?;
            resolve_recipient(&bot, recipient)
                .await
                .map_err(anyhow::Error::msg)
        })
    }

    fn drop_ended_runs<'a>(&'a self, pool: &'a PgPool) -> BoxFuture<'a, ()> {
        use crate::db::projects::runs;
        use crate::services::{project_engine::agent::project_input, turn_orchestrator as queue};
        Box::pin(async move {
            for shared in self.provider_runtimes().await {
                let ai = shared.provider.as_str();
                for channel in queue::boot_queue_channels(&shared.provider, &shared.token_hash).1 {
                    let inputs = queue::live_origins(ai, channel.get());
                    for (_, input, sent) in inputs.unwrap_or_default() {
                        if let Some((id, _)) = project_input(std::slice::from_ref(&input))
                            && let Ok(run) = runs::get(pool, id).await
                            && !sent
                            && (!run.open() || run.evidence["cancel"] == true)
                        {
                            let input = Some(queue::QueuedCancelTarget::Origin(input));
                            let done = self.cancel_waiting_inputs(channel, Some(ai), input);
                            if !done.await.is_ok_and(|report| report.error.is_none()) {
                                tracing::warn!(%channel, %id, "ended project input still waiting");
                            }
                        }
                    }
                }
            }
        })
    }

    fn choose_ai<'a>(&'a self, request: RoutineAiRequest<'a>) -> BoxFuture<'a, Result<RunAi>> {
        use crate::services::chat::models::auto::{ConversationInput, Opener, choose_for_run};
        Box::pin(async move {
            let input = ConversationInput {
                channel: ChannelId::new(request.channel),
                parent: ChannelId::new(request.parent),
                usual: request.usual,
                agent: request.agent,
                text: request.text,
                same_provider_only: request.same_provider_only,
                opener: Opener::Routine,
            };
            let chosen = choose_for_run(request.pool, self, input).await;
            let named = |value: String| (value != "default").then_some(value);
            Ok(RunAi {
                mode: RunAiMode::Auto,
                provider: chosen.provider.as_str().into(),
                model: named(chosen.model),
                effort: named(chosen.effort),
                reason: Some(chosen.reason),
            })
        })
    }

    fn official_ready(
        &self,
        provider: &str,
        parent: u64,
        thread: u64,
    ) -> BoxFuture<'_, Result<(), String>> {
        use crate::services::chat::agy_delivery::official_ready;
        use crate::services::session_host::{surface_policy::mode, terminal_choice::Mode};

        let provider = ProviderKind::from_str(provider);
        Box::pin(async move {
            let Some(provider) = provider.filter(ProviderKind::supports_tui_hosting) else {
                return Ok(());
            };
            if mode(&provider, thread) == Ok(Mode::Tui) {
                return Ok(());
            }
            let owner = super::runtime_resolve::resolve_direct_channel_shared(
                self,
                ChannelId::new(parent),
                &provider,
            )
            .await?;
            official_ready(&provider, thread, &owner.settings).await
        })
    }

    fn resolve<'a>(&'a self, bot: &'a str, channel: u64) -> BoxFuture<'a, RoutineBotHttpResult> {
        if channel == 0 {
            return Box::pin(async {
                Err(("400 Bad Request", "invalid routine destination".to_owned()))
            });
        }
        ((self.bots.messenger)(ChannelId::new(channel)).routine)(self, bot)
    }

    fn withdraw_input(&self, thread: u64, origin: String) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let (id, origin) = (ChannelId::new(thread), QueuedCancelTarget::Origin(origin));
            let report = self.cancel_waiting_inputs(id, None, Some(origin)).await;
            let withdrawn = report.is_ok_and(|report| report.error.is_none());
            withdrawn.then_some(()).context("waiting input remains")
        })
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
            let (owner_bot, pool) = ready_owner(&owner, parent)?;
            if crate::config::remote_agents::blocks_local(parent_channel_id, None) {
                bail!(crate::config::remote_agents::LOCAL_BLOCKED);
            }
            let name = if thread {
                let name = resolve_channel_name(&owner_bot.io, parent).await?;
                if !thread_inheritance_enabled(parent, name.as_deref()) {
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
                    .or_else(|| registered_channel_fallback_name(parent, &kind))
            };
            let settings = owner.settings.read().await;
            if owner.provider != kind || settings.provider != kind {
                bail!("routine target provider differs from channel binding");
            }
            let shared = owner.clone();
            let mut target = (owner_bot.target)(Box::new(move |parent, name, private, strict| {
                let shared = shared.clone();
                Box::pin(async move {
                    let parent = ChannelId::new(parent);
                    let open = ThreadOpen::Routine { private, strict };
                    (shared.messenger(parent).open_thread)(&shared.http, parent, name, open)
                        .await
                        .map(ChannelId::get)
                })
            }));
            let (owner, pool) = (owner.clone(), pool.clone());
            target.steer = Some(Box::new(move |channel, seat, message, text| {
                let (shared, pool) = (owner.clone(), pool.clone());
                Box::pin(async move {
                    use crate::services::agy_acp::steering::LANE_INPUT;
                    use crate::services::chat::input::busy_send::acp_steer::submit;
                    let input = (text, Some(LANE_INPUT.into()));
                    submit(&shared, (channel, &seat), &pool, message, input).await
                })
            }));
            Ok(target)
        })
    }

    fn post_notice<'a>(
        &'a self,
        target: &'a RoutineInputTarget,
        channel: u64,
        content: RoutineNotice,
    ) -> BoxFuture<'a, Result<u64>> {
        Box::pin(target.post_notice(channel, content))
    }

    fn start_agent_turn<'a>(
        &'a self,
        target: &'a RoutineInputTarget,
        request: RoutineTurnStartRequest,
    ) -> BoxFuture<'a, Result<RoutineTurnStartOutcome>> {
        Box::pin(start_routine_turn(self, target, request, || {}))
    }
}

fn ready_owner(owner: &SharedData, channel: ChannelId) -> Result<(RoutineOwner, &PgPool)> {
    if !owner.live_input_ready(channel) {
        bail!("routine channel owner is not reconciled");
    }
    let pool = owner
        .pg_pool
        .as_ref()
        .context("routine channel owner database unavailable")?;
    owner
        .http
        .cached_bot_token
        .get()
        .filter(|token| !token.is_empty())
        .context("routine channel owner token unavailable")?;
    let bot = (owner.runtime_ports.routine_owner)(&owner.http)
        .context("routine channel owner context unavailable")?;
    Ok((bot, pool))
}

pub(super) async fn start_routine_turn(
    registry: &HealthRegistry,
    target: &RoutineInputTarget,
    request: RoutineTurnStartRequest,
    starting: impl FnOnce(),
) -> Result<RoutineTurnStartOutcome> {
    if request.channel_id == 0 || request.parent_channel_id == 0 {
        bail!("invalid routine input channel");
    }
    let parent = ChannelId::new(request.parent_channel_id);
    let channel = ChannelId::new(request.channel_id);
    let provider = ProviderKind::from_str(&request.provider)
        .ok_or_else(|| anyhow!("unknown routine channel provider"))?;
    let thread = if channel != parent {
        let thread = ThreadTurnRuntime::startable_with(registry, parent, &provider, channel, true)
            .await
            .map_err(anyhow::Error::msg)?;
        if !ready_owner(&thread.shared, channel)?.0.owns(target) {
            bail!("routine thread ownership could not be verified");
        }
        Some(thread)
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
    let (bot, pool) = ready_owner(start.shared(), channel)?;
    if !bot.owns(target) {
        bail!("routine channel owner changed before start");
    }
    let pool = pool.clone();
    let lock = PooledAdvisoryLock::acquire(&pool, INPUT_LOCK, &request.origin_id).await?;
    let (turn_id, status) = match start
        .previous(&pool, &request.origin_id)
        .await
        .map_err(anyhow::Error::msg)?
    {
        Some((turn_id, status)) => (turn_id, status),
        None => {
            bind_run_turn(&pool, &request.origin_id, &start.turn_id()).await?;
            if crate::services::session_host::surface_policy::uses_relay(&provider, channel.get()) {
                use crate::services::chat::agy_delivery::official_ready;
                official_ready(&provider, channel.get(), &start.shared().settings)
                    .await
                    .map_err(anyhow::Error::msg)?;
            }
            let outcome = start
                .preserving_prompt_whitespace()
                .start_after_ready(request.prompt, async {
                    claim_routine(
                        &pool,
                        &provider,
                        (parent.get(), channel.get()),
                        &request.admission,
                    )
                    .await
                    .map_err(HeadlessTurnStartError::Conflict)?;
                    starting();
                    Ok(())
                })
                .await?;
            (outcome.turn_id, outcome.status.as_str())
        }
    };
    if let Err(error) = lock.unlock().await {
        tracing::warn!(%error, "routine input admission unlock failed");
    }
    let status = match status {
        "started" => RoutineTurnStartStatus::Started,
        "accepted" => RoutineTurnStartStatus::Accepted,
        "queued" => RoutineTurnStartStatus::Queued,
        "injected" => RoutineTurnStartStatus::Injected,
        status => bail!("routine turn was not accepted: {status}"),
    };
    Ok(RoutineTurnStartOutcome { turn_id, status })
}

pub async fn resolve_recipient(
    shared: &SharedData,
    recipient: &Recipient,
) -> Result<Recipient, &'static str> {
    let settings = shared.settings.read().await;
    recipient.resolve(settings.owner_user_id, &settings.allowed_user_ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::chat::http::dispatch_untrusted_channel_text;
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;

    #[test]
    fn routine_hint_cannot_replace_verified_parent_after_failed_send_pg() {
        use crate::config::snapshot_reader_support::{Fixture, isolated};
        isolated(|| {
            let fixture = Fixture::new();
            let config = "agents:
  - id: actual
    name: Actual
    link_previews: true
    channels:
      claude: {id: '6551003'}
  - id: split-agent
    name: Split
    channels:
      codex: {id: '6551002'}";
            fixture.install(config, config);
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(assert_failed_routine_edit());
        });
    }

    async fn assert_failed_routine_edit() {
        use crate::services::chat::{
            outbound::channel::timed_channel_read, outbound::send_gate::attempt_manual_delivery,
        };
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            "INSERT INTO agents (id, name, provider, discord_channel_cc, discord_channel_cdx)
                 VALUES ('split-agent', 'split agent', 'claude', '6551001', '6551002');
             INSERT INTO routines (id, script_ref, name, agent_id, provider, discord_thread_id, status)
                 VALUES ('codex-routine', 'r.js', 'codex routine', 'split-agent', 'codex', '6551009', 'enabled');",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mock = MockDiscord::start_with(Arc::new(|_, path| {
            let channel = serde_json::json!({
                "id": "6551009", "type": 11, "guild_id": "42",
                "name": "routine", "parent_id": "6551003"
            });
            path.ends_with("/channels/6551009")
                .then_some((200, channel))
        }))
        .await;
        let thread = ChannelId::new(6551009);
        timed_channel_read(&mock.http, thread, "routine_thread")
            .await
            .unwrap();
        let text = "https://example.test";
        let send = || dispatch_untrusted_channel_text(&mock.http, thread, text.to_owned());
        send().await.unwrap();
        let result = attempt_manual_delivery(
            &crate::services::chat::outbound::registry::new_registry(),
            Some(&pool),
            ("channel:6551009", text, "routine-runtime", "command"),
            (None, None),
            Default::default(),
        )
        .await;
        assert!(matches!(result, Err(("503 Service Unavailable", _))));
        send().await.unwrap();
        let writes = mock.requests_for(thread.get());
        let posts: Vec<_> = writes.iter().filter(|w| w.starts_with("POST ")).collect();
        assert_eq!(posts.len(), 2);
        for write in posts {
            let payload: serde_json::Value =
                serde_json::from_str(write.splitn(3, ' ').nth(2).unwrap()).unwrap();
            assert_eq!(payload["flags"], 0, "{write}");
        }
        pool.close().await;
        db.drop().await;
    }
}
