use super::*;
use crate::services::channel_roles::config_projection::{
    inherited_settings_parent, remember_channel_identity,
};
use crate::services::chat::actions::message_menu;
use crate::services::chat::ids::{self, channel_info};
use crate::services::chat::settings::check_owner;
use crate::services::chat::{
    formatting::text_reply, gateway_holder, host_defer_gate, is_sidecar_custom_id,
};
use crate::services::cluster::intake_worker_capabilities::GatewayCandidate;
use crate::services::cluster::{
    intake_router_hook::command_target,
    node_registry::{self, ClusterRuntime},
};
use crate::services::session_host::host_decision::HostDecision;
use crate::services::tui_o::cutover;
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude::{CreateInteractionResponse as Response, Interaction};
use std::sync::atomic::AtomicBool;

use crate::services::chat::input::receive::handle_event;

#[path = "gateway_runtime/command_guard.rs"]
mod command_guard;

#[cfg(all(test, unix))]
#[path = "gateway_runtime/slash_command_tests.rs"]
mod slash_command_tests;

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_bot_start_gateway_runtime(
    token: &str,
    provider: ProviderKind,
    provider_for_error: ProviderKind,
    provider_for_framework: ProviderKind,
    reconcile: Arc<ReconcileBarrier>,
    shared: Arc<SharedData>,
    gateway_lease: Option<crate::db::postgres::AdvisoryLockLease>,
    gateway_waiter: Option<GatewayWaiterGuard>,
    handback_breaker: GatewayHandbackBreaker,
    restored_model_overrides: &[(ChannelId, String)],
    fast_mode_count: usize,
) {
    {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 🔑 dcserver generation: {}",
            shared.restart.current_generation
        );
        if !restored_model_overrides.is_empty() {
            tracing::info!(
                "  [{ts}] 🧩 restored model overrides: {} channel(s)",
                restored_model_overrides.len()
            );
        }
        if fast_mode_count > 0 {
            tracing::info!("  [{ts}] ⚡ restored fast mode channels: {fast_mode_count} channel(s)");
        }
    }

    let token_owned = token.to_string();
    let shared_clone = shared.clone();
    let reconcile_for_setup = reconcile.clone();

    let mut slash_commands = actions::registration::slash_commands();
    let _ = shared
        .known_slash_commands
        .set(slash_commands.iter().map(|c| c.name.to_string()).collect());
    if command_bot_enabled() {
        slash_commands.clear();
    }
    let framework = poise::Framework::builder()
        .options(run_bot_framework_options(slash_commands))
        .setup(move |ctx, _ready, framework| {
            let provider_for_setup = provider_for_framework.clone();
            Box::pin(run_bot_framework_setup(
                ctx,
                _ready,
                framework,
                shared_clone,
                provider_for_setup,
                token_owned,
                reconcile_for_setup,
            ))
        })
        .build();

    let client = gateway_client(token, discord_gateway_intents(), framework)
        .await
        .unwrap_or_else(|_| panic!("Failed to create Discord client"));

    client.cache.set_max_messages(8);

    let gateway_lease_task = if let Some(lease) = gateway_lease {
        let Some(task) = run_bot_spawn_gateway_lease_keepalive(
            lease,
            &shared,
            &provider,
            crate::utils::discord::discord_token_hash(token),
            client.shard_manager.clone(),
            handback_breaker,
        ) else {
            GatewayLeaseOutcome::Failed.release_boot_slot(&shared);
            return;
        };
        Some(task)
    } else {
        None
    };

    run_bot_run_gateway_backend(
        client,
        &provider_for_error,
        gateway_waiter,
        gateway_lease_task,
        reconcile,
    )
    .await;
}

pub(crate) fn run_bot_framework_options(
    commands: Vec<poise::Command<Data, Error>>,
) -> poise::FrameworkOptions<Data, Error> {
    poise::FrameworkOptions {
        commands,
        on_error: |error| Box::pin(command_guard::on_error(error)),
        command_check: Some(|ctx| Box::pin(command_guard::check(ctx))),
        event_handler: |framework, event| {
            let ctx = framework.serenity_context;
            Box::pin(crate::logging::intake_stage::gateway(
                inbound_message_id(ctx, event),
                handle_event(ctx, event, framework.user_data),
            ))
        },
        ..Default::default()
    }
}

fn inbound_message_id(ctx: &serenity::Context, event: &serenity::FullEvent) -> Option<u64> {
    match event {
        serenity::FullEvent::Message { new_message }
            if new_message.author.id != ctx.cache.current_user().id =>
        {
            Some(new_message.id.get())
        }
        _ => None,
    }
}

async fn gateway_client(
    token: &str,
    intents: serenity::GatewayIntents,
    framework: impl serenity::Framework + 'static,
) -> Result<serenity::Client, serenity::Error> {
    let http = crate::services::chat::outbound::rest::build_serenity_http(token);
    let loopback = http.proxy.is_some();
    let client = serenity::ClientBuilder::new_with_http(http, intents)
        .framework(framework)
        .await?;

    if loopback {
        let mut url = client.ws_url.lock().await;
        *url = adk_runtime::services::discord_http::validated_gateway_url(&url).unwrap_or_else(
            |reason| {
                eprintln!("Discord loopback Gateway rejected: {reason}");
                std::process::exit(1);
            },
        );
    }

    Ok(client)
}

pub(super) struct CommandBot {
    registry: Arc<status::HealthRegistry>,
    cluster: ClusterRuntime,
    guild: serenity::GuildId,
    options: poise::FrameworkOptions<Data, Error>,
    manager: Option<Arc<serenity::ShardManager>>,
    receiver: std::sync::OnceLock<GatewayCandidate>,
    pool: Option<sqlx::PgPool>,
    presses: message_menu::Presses,
}

#[async_trait::async_trait]
impl serenity::Framework for CommandBot {
    async fn init(&mut self, client: &serenity::Client) {
        self.manager = Some(client.shard_manager.clone());
    }

    async fn dispatch(&self, ctx: serenity::Context, event: serenity::FullEvent) {
        match event {
            serenity::FullEvent::Ready { data_about_bot }
                if Some(data_about_bot.application.id) == ctx.http.application_id() =>
            {
                let app = data_about_bot.application.id.to_string();
                self.receiver
                    .get_or_init(|| GatewayCandidate::register("command", &app));
                if let Some(pool) = self.pool.as_ref().filter(|_| self.cluster.is_clustered())
                    && let Err(error) = node_registry::refresh_worker_node_runtime_capabilities(
                        pool,
                        self.cluster.instance_id(),
                    )
                    .await
                {
                    tracing::warn!(%error, "Command gateway registration delayed until heartbeat");
                }
                match admitted(ctx.http.get_channels(self.guild)).await {
                    Ok(channels) => channels
                        .iter()
                        .for_each(|channel| remember_channel_identity(&channel_info(channel))),
                    Err(_) => tracing::warn!("Command gateway channel names unavailable"),
                }
                if self.leader() {
                    actions::registration::register(&ctx, self.guild, &self.options.commands).await;
                }
            }
            serenity::FullEvent::InteractionCreate { interaction }
                if interaction.guild_id() == Some(self.guild)
                    && Some(interaction.application_id()) == ctx.http.application_id() =>
            {
                self.receive(&ctx, &interaction).await;
            }
            _ => {}
        }
    }
}

const UNAVAILABLE: &str = "이 채널의 실행 컴퓨터에 명령을 보낼 수 없어요. 실행 컴퓨터의 명령 봇 연결을 확인한 뒤 다시 시도해 주세요.";
const DENIED: &str = "이 채널에서 명령을 실행할 권한이 없어요.";

enum CommandRoute {
    Run,
    Skip,
    Unavailable,
}

fn command_receivers<'a>(
    nodes: &'a [serde_json::Value],
    event: &Interaction,
) -> std::collections::BTreeSet<&'a str> {
    let app = serde_json::Value::String(event.application_id().to_string());
    nodes
        .iter()
        .filter(|node| {
            node["status"] == "online"
                && node["capabilities"]["discord_gateway_candidates"]["command"]
                    .as_array()
                    .is_some_and(|ids| ids.contains(&app))
        })
        .filter_map(|node| node["instance_id"].as_str())
        .collect()
}

impl CommandBot {
    pub(super) fn new(
        registry: Arc<status::HealthRegistry>,
        cluster: ClusterRuntime,
        guild: serenity::GuildId,
        pool: Option<sqlx::PgPool>,
    ) -> Self {
        Self {
            registry,
            cluster,
            guild,
            manager: None,
            receiver: std::sync::OnceLock::new(),
            pool,
            presses: message_menu::Presses::default(),
            options: poise::FrameworkOptions {
                commands: actions::registration::command_bot_commands(),
                ..Default::default()
            },
        }
    }

    pub(super) async fn start(self) {
        let command = crate::domain::bot_role::UtilityBotRole::Command;
        let Some(http) = crate::services::chat::outbound::bot_http::clients(&self.registry)
            .utility_bot(command)
            .client()
            .http
            .clone()
        else {
            tracing::error!("Command bot credentials unavailable");
            return;
        };
        match gateway_client(http.token(), serenity::GatewayIntents::empty(), self).await {
            Ok(mut client) => {
                if client.start().await.is_err() {
                    tracing::error!("Command gateway stopped");
                }
            }
            Err(_) => tracing::error!("Command gateway initialization failed"),
        }
    }

    fn leader(&self) -> bool {
        self.cluster.leader_epoch().is_some()
    }

    async fn gateway(&self, data: &Data) -> Result<Option<String>, ()> {
        let pool = data.shared.pg_pool.as_ref().ok_or(())?;
        let (token, provider) = (&data.shared.token_hash, data.provider.as_str());
        gateway_holder::registered_gateway_holder(pool, token, provider)
            .await
            .map_err(|_| ())
    }

    async fn route(
        &self,
        data: &Data,
        channel: ChannelId,
        name: &str,
        event: &Interaction,
    ) -> Result<CommandRoute, &'static str> {
        use CommandRoute::*;
        let here = self.cluster.instance_id();
        let gateway = self.gateway(data).await.map_err(|_| "gateway_lookup")?;
        if !self.cluster.is_clustered() {
            return match self.execution_node(data, channel, gateway).await {
                Ok(Some(id)) if id != here => Ok(Unavailable),
                Ok(_) => Ok(Run),
                Err(()) => Err("execution_lookup"),
            };
        }
        let nodes = crate::services::chat::actions::node_choice::registry_nodes(
            data.shared.pg_pool.as_ref(),
        )
        .await
        .map_err(|_| "receiver_lookup")?;
        let receivers = command_receivers(&nodes, event);
        let receiver = |id: &str| receivers.get(id).copied();
        let provider = gateway.as_deref().and_then(receiver);
        let primary = provider
            .or_else(|| receivers.first().copied())
            .or_else(|| self.leader().then_some(here));
        let selected = match name {
            "allowall" => provider,
            "help" | "node" | "sidecar" | "model" | "find" => primary,
            _ => {
                let target = self.execution_node(data, channel, gateway).await;
                let shared = event.as_autocomplete().is_none()
                    && matches!(
                        name,
                        "status" | "stop" | "clear" | "resume" | "system-prompt" | "usage-footer"
                    );
                match target {
                    Ok(Some(id)) => receiver(&id).or(primary.filter(|_| shared)),
                    Ok(None) if shared => node_registry::online_hub(&nodes)
                        .and_then(|n| receiver(n["instance_id"].as_str()?))
                        .or(primary),
                    Err(()) if name == "status" => primary,
                    _ => None,
                }
            }
        };
        Ok(match selected {
            Some(id) if id == here => Run,
            None if primary == Some(here) => Unavailable,
            _ => Skip,
        })
    }

    async fn execution_node(
        &self,
        data: &Data,
        channel: ChannelId,
        gateway: Option<String>,
    ) -> Result<Option<String>, ()> {
        let (shared, provider) = (&data.shared, &data.provider);
        let pool = shared.pg_pool.as_ref().ok_or(())?;
        let policy = inherited_settings_parent(channel).map_or(channel, |(parent, _)| parent);
        let home = cutover::with_boot_channels(|boot| {
            Some(boot?.home_for(policy.get(), provider.as_str())?.1)
        });
        let chosen = crate::services::chat::actions::node_choice::channel_node_override(
            pool, provider, channel,
        );
        let host = host_defer_gate::host_decision_of(shared, provider, channel.get());
        let nodes = async {
            Ok(match host.await {
                HostDecision::Hosted { execution_node, .. } => [Some(execution_node), None, home],
                HostDecision::Unconfigured => {
                    [None, chosen.await.map_err(|e| e.to_string())?, home]
                }
                HostDecision::Hold(reason) => return Err(reason.to_string()),
            })
        };
        command_target(pool, provider.as_str(), gateway, [channel, policy], nodes)
            .await
            .map_err(|_| ())
    }

    async fn authorized(&self, data: &Data, user: &serenity::User, name: &str) -> Result<bool, ()> {
        if user.bot {
            return Ok(false);
        }
        if name == "help" {
            return Ok(true);
        }
        let user_id = ids::user_id(user.id);
        if !check_auth(user_id, &user.name, &data.shared, &data.token).await {
            return Ok(false);
        }
        if name == "allowall" && !check_owner(user_id, &data.shared).await {
            return Ok(false);
        }
        if data
            .shared
            .settings
            .read()
            .await
            .allows_human_input(user.id.get())
        {
            return Ok(true);
        }
        if !self.cluster.is_clustered() {
            return Ok(data
                .shared
                .bot_connected
                .load(std::sync::atomic::Ordering::SeqCst));
        }
        Ok(self.gateway(data).await?.as_deref() == Some(self.cluster.instance_id()))
    }

    async fn receive(&self, ctx: &serenity::Context, event: &Interaction) {
        let (channel, payload, user, name) = match event {
            Interaction::Command(c) | Interaction::Autocomplete(c) => (
                ids::channel_id(c.channel_id),
                c.channel.as_ref(),
                &c.user,
                if message_menu::is_menu(c) {
                    message_menu::NAME
                } else {
                    c.data.name.as_str()
                },
            ),
            Interaction::Modal(m) if message_menu::target(&m.data.custom_id).is_some() => (
                ids::channel_id(m.channel_id),
                m.channel.as_ref(),
                &m.user,
                message_menu::NAME,
            ),
            Interaction::Component(c) => {
                let channel = ids::channel_id(c.channel_id);
                let id = &c.data.custom_id;
                let name = if let Some(name) = crate::services::chat::a2ui::command::route(id) {
                    name
                } else if message_menu::target(id).is_some() {
                    message_menu::NAME
                } else if actions::node::is_node_picker_custom_id(id) {
                    "node"
                } else if is_sidecar_custom_id(id) {
                    "sidecar"
                } else if actions::config::parse_model_picker_custom_id(id, channel)
                    .is_some_and(|(_, target)| target == channel)
                {
                    "model"
                } else {
                    return;
                };
                (channel, c.channel.as_ref(), &c.user, name)
            }
            _ => return,
        };
        let picker = match event {
            Interaction::Component(c) => actions::node::node_picker_target(&c.data.custom_id)
                .or_else(|| message_menu::target(&c.data.custom_id)),
            Interaction::Modal(m) => message_menu::target(&m.data.custom_id),
            _ => None,
        };
        let deadline = actions::autocomplete::interaction_deadline(Some(event.id()));
        let here = gateway_holder::gateway_instance_tag(self.cluster.instance_id());
        if let Some(opener) = picker.filter(|target| *target != here) {
            if name == message_menu::NAME && self.leader() {
                let receiving = async {
                    match self.receiving(event, opener).await {
                        Ok(receiving) => receiving,
                        Err(error) => {
                            tracing::warn!(%error, "menu opener lookup failed");
                            std::future::pending().await
                        }
                    }
                };
                if tokio::time::timeout_at(deadline.into(), receiving).await != Ok(true) {
                    self.answer_interaction(ctx, event, message_menu::PRESS_AGAIN)
                        .await;
                }
            }
            return;
        }
        let route = async {
            use command_guard::provider_data;
            let data =
                provider_data(ctx, &self.registry, self.guild, channel, payload, name).await?;
            let parent =
                crate::services::channel_roles::config_projection::known_thread_parent(channel)
                    .map(ChannelId::new)
                    .unwrap_or(channel);
            let data = if name == "model" {
                data
            } else {
                data.selected(channel, parent, name == "stop", None)
                    .await
                    .map_err(|_| "selected_provider")?
                    .unwrap_or(data)
            };
            let route = if picker.is_some() {
                CommandRoute::Run
            } else {
                self.route(&data, channel, name, event).await?
            };
            Ok::<_, &'static str>((route, data))
        };
        let result = tokio::time::timeout_at(deadline.into(), route).await;
        let (notice, reason) = match result {
            Ok(Ok((CommandRoute::Skip, _))) => return,
            Ok(Ok((CommandRoute::Unavailable, _))) => (UNAVAILABLE, "no_command_receiver"),
            Ok(Ok((CommandRoute::Run, data))) => {
                let auth = self.authorized(&data, user, name);
                match tokio::time::timeout_at(deadline.into(), auth).await {
                    Ok(Ok(true)) if std::time::Instant::now() < deadline => {
                        return self.run(ctx, event, &data, name).await;
                    }
                    Ok(Ok(false)) => (DENIED, "not_authorized"),
                    Ok(Err(())) => (UNAVAILABLE, "authorization_gateway"),
                    _ => (UNAVAILABLE, "authorization_deadline"),
                }
            }
            _ if picker.is_none() && !self.leader() => return,
            Ok(Err(reason)) => (UNAVAILABLE, reason),
            Err(_) => (UNAVAILABLE, "routing_deadline"),
        };
        tracing::warn!(%channel, command = name, component = event.as_message_component().is_some(), reason, "Command interaction refused");
        self.answer_interaction(ctx, event, notice).await;
    }

    async fn receiving(&self, event: &Interaction, opener: &str) -> Result<bool, String> {
        let nodes =
            crate::services::chat::actions::node_choice::registry_nodes(self.pool.as_ref()).await;
        let nodes = nodes.map_err(|error| error.to_string())?;
        Ok(command_receivers(&nodes, event)
            .iter()
            .any(|id| gateway_holder::gateway_instance_tag(id) == opener))
    }

    async fn answer_interaction(&self, ctx: &serenity::Context, event: &Interaction, notice: &str) {
        let reply = if event.as_autocomplete().is_some() {
            Response::Autocomplete(serenity::CreateAutocompleteResponse::new())
        } else {
            Response::Message(text_reply::response().content(notice).ephemeral(true))
        };
        let _ = ctx
            .http
            .create_interaction_response(event.id(), event.token(), &reply, Vec::new())
            .await;
    }

    async fn run(&self, ctx: &serenity::Context, event: &Interaction, data: &Data, name: &str) {
        if name == message_menu::NAME {
            let here = gateway_holder::gateway_instance_tag(self.cluster.instance_id());
            return message_menu::handle(&self.presses, ctx, event, data, &here).await;
        }
        match event {
            Interaction::Component(c) => {
                let result =
                    crate::services::chat::input::receive::handle_command_panel(ctx, c, data, name)
                        .await;
                if result.is_err() {
                    tracing::warn!("Command panel interaction failed");
                }
            }
            Interaction::Command(c) | Interaction::Autocomplete(c) => {
                self.dispatch_command(ctx, data, c, event.as_autocomplete().is_some())
                    .await
            }
            _ => {}
        }
    }

    async fn dispatch_command(
        &self,
        ctx: &serenity::Context,
        data: &Data,
        c: &serenity::CommandInteraction,
        autocomplete: bool,
    ) {
        let Some(shard_manager) = &self.manager else {
            return;
        };
        let framework = poise::FrameworkContext {
            serenity_context: ctx,
            options: &self.options,
            user_data: data,
            shard_manager,
        };
        let invocation =
            tokio::sync::Mutex::new(Box::new(()) as Box<dyn std::any::Any + Send + Sync>);
        let args = c.data.options();
        let mut tree = Vec::new();
        if autocomplete {
            let sent = AtomicBool::new(false);
            let _ = poise::dispatch::dispatch_autocomplete(
                framework,
                c,
                &sent,
                &invocation,
                &args,
                &mut tree,
            )
            .await;
            return;
        }
        let private = match c.data.name.as_str() {
            "sidecar" | "usage-footer" | "find" => true,
            "skill" => !args.iter().any(|arg| {
                arg.name == "skill"
                    && matches!(
                        arg.value,
                        serenity::ResolvedValue::String(
                            "clear" | "stop" | "health" | "status" | "help"
                        )
                    )
            }),
            "tool-call" | "thinking" => {
                let action = self
                    .options
                    .commands
                    .iter()
                    .find(|cmd| cmd.name == c.data.name.as_str())
                    .and_then(|cmd| cmd.parameters.first());
                args.iter().any(|arg| {
                    let serenity::ResolvedValue::Integer(index) = arg.value else {
                        return false;
                    };
                    action
                        .and_then(|param| param.choices.get(index as usize))
                        .is_some_and(|choice| choice.name == "status")
                })
            }
            "status" | "queue" => args
                .iter()
                .any(|arg| matches!(arg.value, serenity::ResolvedValue::Boolean(true))),
            "compact" => crate::services::session_host::surface_policy::uses_relay(
                &data.provider,
                c.channel_id.get(),
            ),
            _ => false,
        };
        let ack =
            Response::Defer(serenity::CreateInteractionResponseMessage::new().ephemeral(private));
        if c.create_response(ctx, ack).await.is_err() {
            return;
        }
        let sent = AtomicBool::new(true);
        if poise::dispatch::dispatch_interaction(framework, c, &sent, &invocation, &args, &mut tree)
            .await
            .is_err()
        {
            tracing::warn!("Command dispatch failed");
            let _ = c
                .create_followup(
                    ctx,
                    text_reply::followup()
                        .content("명령을 실행하지 못했어요.")
                        .ephemeral(true),
                )
                .await;
        }
    }
}
