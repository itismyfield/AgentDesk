use super::*;
use crate::services::chat::formatting::Context;
use crate::services::chat::session_runtime::DiscordSession;
use crate::services::chat::terminal::relay_e2e::discord_mock;
use crate::services::cluster::node_registry::{
    ClusterRuntime, register_boot_for_tests, register_intake_worker_provider,
};
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[derive(Default)]
struct Network {
    reject_ack: bool,
    thread: bool,
    failed: bool,
    payload: bool,
}

struct Rig {
    binding: (u64, &'static str),
    node: Option<&'static str>,
    extra: Option<fn() -> poise::Command<Data, Error>>,
    ctx: serenity::Context,
    replies: Arc<std::sync::Mutex<Vec<Value>>>,
    writes: Arc<std::sync::Mutex<Vec<String>>>,
    messages: Arc<std::sync::Mutex<Vec<Value>>>,
    mock: discord_mock::DiscordMockState,
    payload: Value,
    servers: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        for server in &self.servers {
            server.abort();
        }
    }
}

impl Rig {
    async fn new() -> Self {
        Self::new_for_channel("example-cc").await
    }

    async fn new_for_channel(name: &str) -> Self {
        Self::network(
            name,
            Network {
                payload: true,
                ..Network::default()
            },
        )
        .await
    }

    async fn network(name: &str, network: Network) -> Self {
        let mock = discord_mock::DiscordMockState::new();
        let parent = discord_mock::CHANNEL_ID + 10;
        if network.thread {
            mock.add_thread(discord_mock::CHANNEL_ID, parent);
            mock.name_channel(parent, name);
        } else {
            mock.name_channel(discord_mock::CHANNEL_ID, name);
        }
        let (backend, gateway, server) = discord_mock::start(mock.clone()).await;
        let replies = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = replies.clone();
        let callbacks = replies.clone();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let extra_writes = writes.clone();
        let messages = Arc::new(std::sync::Mutex::new(Vec::new()));
        let extra_messages = messages.clone();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let listed = json!([discord_mock::guild_channel_json(COMMAND_CHANNEL, name)]);
        let app = axum::Router::new()
            .route(
                "/api/v10/guilds/{guild}/channels",
                axum::routing::get(move || async move { axum::Json(listed) }),
            )
            .route(
                "/api/v10/interactions/{id}/{token}/callback",
                axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                    let recorded = recorded.clone();
                    async move {
                        use axum::response::IntoResponse;
                        recorded.lock().unwrap().push(body);
                        if network.reject_ack {
                            (
                                axum::http::StatusCode::NOT_FOUND,
                                axum::Json(
                                    json!({"code": 10062, "message": "Unknown interaction"}),
                                ),
                            )
                                .into_response()
                        } else {
                            axum::http::StatusCode::NO_CONTENT.into_response()
                        }
                    }
                }),
            )
            .fallback(move |request: axum::http::Request<axum::body::Body>| {
                let client = client.clone();
                let backend = backend.clone();
                let extra_writes = extra_writes.clone();
                let callbacks = callbacks.clone();
                let extra_messages = extra_messages.clone();
                async move {
                    let method = request.method().clone();
                    let uri = request.uri().to_string();
                    if method != axum::http::Method::GET {
                        extra_writes
                            .lock()
                            .unwrap()
                            .push(format!("{method} {}", request.uri()));
                    }
                    if network.failed && request.method() == axum::http::Method::GET {
                        return (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            axum::body::Bytes::from_static(b"{}"),
                        );
                    }
                    if method == axum::http::Method::GET
                        && request_uri_is_webhook(&uri)
                        && uri.ends_with("/messages/@original")
                    {
                        if uri.contains("/event-fixture/") && callbacks.lock().unwrap().is_empty() {
                            return (
                                axum::http::StatusCode::NOT_FOUND,
                                axum::body::Bytes::from_static(
                                    br#"{"code":10008,"message":"Unknown Message"}"#,
                                ),
                            );
                        }
                        return (
                            axum::http::StatusCode::OK,
                            axum::body::Bytes::from(
                                discord_mock::history_message_json(7678003, "", true).to_string(),
                            ),
                        );
                    }
                    let url = format!("{backend}{}", request.uri());
                    let headers = request.headers().clone();
                    let body = axum::body::to_bytes(request.into_body(), 1024 * 1024)
                        .await
                        .unwrap();
                    if method != axum::http::Method::GET
                        && let Ok(message) = serde_json::from_slice::<Value>(&body)
                    {
                        extra_messages.lock().unwrap().push(message.clone());
                        if request_uri_is_webhook(&url) {
                            return (
                                axum::http::StatusCode::OK,
                                axum::body::Bytes::from(
                                    discord_mock::history_message_json(
                                        7678003,
                                        message["content"].as_str().unwrap_or_default(),
                                        true,
                                    )
                                    .to_string(),
                                ),
                            );
                        }
                    }
                    let response = client
                        .request(method, url)
                        .headers(headers)
                        .body(body)
                        .send()
                        .await
                        .unwrap();
                    let status = response.status();
                    (status, response.bytes().await.unwrap())
                }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let frontend = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ctx = discord_mock::serenity_context(format!("http://{address}"), gateway).await;
        ctx.http
            .set_application_id(serenity::ApplicationId::new(discord_mock::BOT_ID));
        let payload = if network.payload {
            json!({"id": discord_mock::CHANNEL_ID.to_string(), "name": name,
                "type": if network.thread {11} else {0},
                "parent_id": network.thread.then(|| parent.to_string())})
        } else {
            Value::Null
        };
        Self {
            binding: (
                if network.thread {
                    parent
                } else {
                    discord_mock::CHANNEL_ID
                },
                match name {
                    "example-cdx" => "codex",
                    "example-ag" => "antigravity",
                    _ => "claude",
                },
            ),
            node: None,
            extra: None,
            ctx,
            replies,
            writes,
            messages,
            mock,
            payload,
            servers: vec![server, frontend],
        }
    }

    async fn invoke(&self, data: &Data, name: &str, focused: Option<(&str, &str)>) -> Value {
        self.invoke_inner(data, name, focused, focused.is_some())
            .await
    }

    #[cfg(unix)]
    async fn invoke_cancel(&self, data: &Data, id: Option<&str>) -> Value {
        self.replies.lock().unwrap().clear();
        self.messages.lock().unwrap().clear();
        let _ =
            data.shared
                .http
                .gateway
                .set(crate::services::chat::outbound::bot_http::connection(
                    self.ctx.clone(),
                ));
        self.invoke_inner(
            data,
            "cancel-queued",
            id.map(|id| ("message_id", id)),
            false,
        )
        .await
    }

    async fn command_bot(&self, data: &Data) -> CommandBot {
        let node = self.node.unwrap();
        let registry = Arc::new(crate::new_registry());
        let _ = data.shared.http.cached_bot_token.set(data.token.clone());
        registry
            .register_standby("claude".into(), data.shared.clone())
            .await;
        let cluster = ClusterRuntime::test_node(node, node == "desk-A");
        CommandBot::new(
            registry,
            cluster,
            serenity::GuildId::new(COMMAND_GUILD),
            data.shared.pg_pool.clone(),
        )
    }

    async fn ready(&self, data: &Data) -> CommandBot {
        let data_about_bot = serde_json::from_value(json!({
            "v": 10, "user": discord_mock::discord_user_json(discord_mock::BOT_ID, "queue-bot", true),
            "guilds": [], "session_id": "command", "resume_gateway_url": "wss://example.invalid",
            "shard": [0, 1], "application": {"id": discord_mock::BOT_ID.to_string(), "flags": 0}
        }))
        .unwrap();
        let bot = self.command_bot(data).await;
        serenity::Framework::dispatch(
            &bot,
            self.ctx.clone(),
            serenity::FullEvent::Ready { data_about_bot },
        )
        .await;
        bot
    }

    fn shard_manager(&self) -> Arc<serenity::gateway::ShardManager> {
        let (manager, _) =
            serenity::gateway::ShardManager::new(serenity::gateway::ShardManagerOptions {
                data: self.ctx.data.clone(),
                event_handlers: vec![],
                raw_event_handlers: vec![],
                framework: Arc::new(std::sync::OnceLock::new()),
                shard_index: 0,
                shard_init: 0,
                shard_total: 1,
                ws_url: Arc::new(tokio::sync::Mutex::new("ws://127.0.0.1:1".into())),
                cache: self.ctx.cache.clone(),
                http: self.ctx.http.clone(),
                intents: serenity::GatewayIntents::empty(),
                presence: None,
            });
        manager
    }

    async fn invoke_inner(
        &self,
        data: &Data,
        name: &str,
        focused: Option<(&str, &str)>,
        autocomplete: bool,
    ) -> Value {
        if self.node.is_none() {
            let mut config = crate::config_live_reload::current()
                .as_deref()
                .cloned()
                .unwrap_or_default();
            if config
                .agents
                .iter()
                .all(|agent| agent.id == "slash-fixture")
            {
                config.agents = serde_json::from_value(json!([{
                    "id":"slash-fixture", "name":"Slash", "provider":self.binding.1,
                    "channels":{(self.binding.1):self.binding.0.to_string()}
                }]))
                .unwrap();
                crate::config_live_reload::install(config);
            }
        }
        let mut commands = crate::commands::registration::slash_commands();
        commands.extend(self.extra.map(|command| command()));
        let options = run_bot_framework_options(commands);
        let registered = options.commands.iter().find(|c| c.name == name).unwrap();
        let command_tree = [registered];
        let manager = self.shard_manager();
        let raw_options = focused.map_or(json!([]), |(parameter, value)| {
            let choice = registered
                .parameters
                .iter()
                .find(|arg| arg.name == parameter)
                .and_then(|arg| arg.choices.iter().position(|choice| choice.name == value));
            match choice {
                Some(choice) => json!([{"type": 4, "name": parameter, "value": choice}]),
                None => {
                    json!([{"type": 3, "name": parameter, "value": value, "focused": autocomplete}])
                }
            }
        });
        let mut user = serenity::User::default();
        user.id = serenity::UserId::new(42);
        user.name = "slash-fixture".into();
        let millis = chrono::Utc::now().timestamp_millis() as u64;
        let interaction_id = (millis - 1_420_070_400_000) << 22;
        let interaction: serenity::CommandInteraction = serde_json::from_value(json!({
            "id": interaction_id.to_string(), "application_id": discord_mock::BOT_ID.to_string(),
            "data": {"id": "7678002", "name": name, "type": 1, "resolved": {}, "options": raw_options},
            "guild_id": COMMAND_GUILD.to_string(), "channel": self.payload, "channel_id": discord_mock::CHANNEL_ID.to_string(),
            "member": null, "user": user, "token": "fixture-token", "version": 1,
            "app_permissions": null, "locale": "en-US", "guild_locale": null,
            "entitlements": [], "context": null, "attachment_size_limit": 8388608
        })).unwrap();
        if self.node.is_some() {
            let mut interaction = interaction;
            let payload = interaction.channel.as_mut().unwrap();
            interaction.channel_id =
                serenity::ChannelId::new(COMMAND_CHANNEL + u64::from(payload.parent_id.is_some()));
            payload.id = interaction.channel_id;
            let mut bot = self.command_bot(data).await;
            bot.manager = Some(manager);
            let interaction = if autocomplete {
                serenity::Interaction::Autocomplete(interaction)
            } else {
                serenity::Interaction::Command(interaction)
            };
            serenity::Framework::dispatch(
                &bot,
                self.ctx.clone(),
                serenity::FullEvent::InteractionCreate { interaction },
            )
            .await;
            return json!({"replies": *self.replies.lock().unwrap(), "messages": *self.messages.lock().unwrap()});
        }
        let args = interaction.data.options();
        let sent = AtomicBool::new(false);
        let invocation_data: tokio::sync::Mutex<Box<dyn std::any::Any + Send + Sync>> =
            tokio::sync::Mutex::new(Box::new(()));
        let app = poise::ApplicationContext {
            interaction: &interaction,
            interaction_type: if autocomplete {
                poise::CommandInteractionType::Autocomplete
            } else {
                poise::CommandInteractionType::Command
            },
            args: &args,
            has_sent_initial_response: &sent,
            framework: poise::FrameworkContext {
                serenity_context: &self.ctx,
                options: &options,
                user_data: data,
                shard_manager: &manager,
            },
            command_tree: &command_tree,
            invocation_data: &invocation_data,
            __non_exhaustive: (),
        };
        if autocomplete {
            let mut tree = Vec::new();
            let result = poise::dispatch::dispatch_autocomplete(
                app.framework,
                &interaction,
                &sent,
                &invocation_data,
                &args,
                &mut tree,
            )
            .await;
            assert!(
                result.is_ok()
                    || matches!(
                        result,
                        Err(poise::FrameworkError::CommandCheckFailed { .. })
                    )
            );
            assert!(
                self.writes.lock().unwrap().is_empty(),
                "unexpected non-callback HTTP write"
            );
            let mut replies = self.replies.lock().unwrap();
            assert!(replies.len() <= 1, "autocomplete must answer at most once");
            let Some(mut response) = replies.pop() else {
                return Value::Null;
            };
            assert_eq!(
                response["type"], 8,
                "autocomplete cannot send a command reply"
            );
            response["data"].take()
        } else {
            let mut tree = Vec::new();
            let result = poise::dispatch::dispatch_interaction(
                app.framework,
                &interaction,
                &sent,
                &invocation_data,
                &args,
                &mut tree,
            )
            .await;
            let allowed = result.is_ok();
            match result {
                Err(error) if self.extra.is_some() => error.handle(&options).await,
                result => assert!(
                    allowed
                        || matches!(
                            result,
                            Err(poise::FrameworkError::CommandCheckFailed { .. })
                        )
                ),
            }
            assert!(
                matches!(name, "cancel-queued" | "effort" | "usage-footer")
                    || self.writes.lock().unwrap().len() == usize::from(name == "find"),
                "unexpected non-callback HTTP write"
            );
            json!({"allowed": allowed, "replies": *self.replies.lock().unwrap(), "messages": *self.messages.lock().unwrap()})
        }
    }
}

fn fixture_runtime_root(path: &std::path::Path) -> crate::config::TestEnvVarGuard {
    crate::config::test_env_lock::assert_shared_test_env_lock_held();
    crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", path)
}

fn isolated(work: impl std::future::Future<Output = ()>) {
    let root = tempfile::tempdir().unwrap();
    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let _root = fixture_runtime_root(root.path());
    crate::config_live_reload::install(crate::config::Config::default());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(work);
}

fn data(provider: ProviderKind) -> Data {
    let mut shared = crate::discord_fixture::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    Data {
        shared,
        token: "fixture-token".into(),
        provider,
    }
}

fn failed_event(kind: &str, answered: bool) -> (String, Vec<Value>) {
    let mut callbacks = Vec::new();
    let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
        isolated(async {
            let rig = Rig::new().await;
            let mut message = discord_mock::history_message_json(7678003, "private-input", false);
            message["author"]["username"] = json!("private-name");
            let event = if kind == "message" {
                serenity::FullEvent::Message {
                    new_message: serde_json::from_value(message).unwrap(),
                }
            } else {
                let payload = match kind {
                    "button" => json!({"custom_id":"a2c:private-id:1", "component_type":2}),
                    "select" => json!({"custom_id":"a2c:private-id:2", "component_type":3,
                        "values":["private-choice"]}),
                    "modal" => json!({"custom_id":"a2m:private-id:3", "components":[
                        {"type":1,"components":[{"type":4,"custom_id":"comment","value":"private-note"}]}]}),
                    _ => unreachable!(),
                };
                let interaction: Interaction = serde_json::from_value(json!({
                    "type": if kind == "modal" {5} else {3},
                    "id":"7678004", "application_id":discord_mock::BOT_ID.to_string(),
                    "channel_id":discord_mock::CHANNEL_ID.to_string(), "guild_id":COMMAND_GUILD.to_string(),
                    "user":message["author"], "message":message, "data":payload,
                    "token":"event-fixture", "version":1, "locale":"ko",
                    "entitlements":[], "attachment_size_limit":8388608
                })).unwrap();
                if answered {
                    interaction
                        .as_message_component()
                        .unwrap()
                        .create_response(
                            &rig.ctx.http,
                            Response::Message(
                                serenity::CreateInteractionResponseMessage::new().content("done"),
                            ),
                        )
                        .await
                        .unwrap();
                }
                serenity::FullEvent::InteractionCreate { interaction }
            };
            let mut options = run_bot_framework_options(Vec::new());
            options.event_handler = |_, event| {
                Box::pin(async move {
                    let cause = match event {
                        serenity::FullEvent::Message { new_message } => {
                            anyhow::anyhow!("disk full for {}", new_message.content)
                        }
                        serenity::FullEvent::InteractionCreate {
                            interaction: Interaction::Modal(_),
                        } => {
                            anyhow::anyhow!("disk full for private-note")
                        }
                        serenity::FullEvent::InteractionCreate {
                            interaction: Interaction::Component(c),
                        } if matches!(
                            c.data.kind,
                            serenity::ComponentInteractionDataKind::StringSelect { .. }
                        ) =>
                        {
                            anyhow::anyhow!("disk full for private-choice")
                        }
                        _ => anyhow::anyhow!("disk full"),
                    };
                    Err(cause.context("save failed for private-name").into())
                })
            };
            poise::dispatch_event(
                poise::FrameworkContext {
                    serenity_context: &rig.ctx,
                    options: &options,
                    user_data: &data(ProviderKind::Claude),
                    shard_manager: &rig.shard_manager(),
                },
                event,
            )
            .await;
            callbacks = rig.replies.lock().unwrap().clone();
            assert!(rig.writes.lock().unwrap().is_empty());
        });
    });
    (logs, callbacks)
}

#[test]
fn event_handler_logs_cause_chain_without_discord_input() {
    for (kind, prefix) in [
        ("button", "a2c"),
        ("select", "a2c"),
        ("modal", "a2m"),
        ("message", ""),
    ] {
        let (logs, callbacks) = failed_event(kind, false);
        assert!(
            logs.lines().any(|line| {
                line.contains("save failed")
                    && line.contains("disk full")
                    && line.contains(&discord_mock::CHANNEL_ID.to_string())
                    && line.contains(kind)
                    && line.contains(prefix)
            }),
            "{kind}: {logs}"
        );
        assert!(!logs.contains("private-"), "{kind}: {logs}");
        if kind == "message" {
            assert!(callbacks.is_empty());
        }
    }
}

#[test]
fn event_handler_replies_privately_only_when_unanswered() {
    for kind in ["button", "select", "modal"] {
        let (_, replies) = failed_event(kind, false);
        assert_eq!(replies.len(), 1, "{kind}: {replies:?}");
        assert_eq!(replies[0]["type"], 4);
        assert_eq!(replies[0]["data"]["flags"].as_u64().unwrap() & 64, 64);
        assert_eq!(
            replies[0]["data"]["content"],
            "처리하지 못했어요. 다시 눌러 주세요"
        );
    }
    let (_, replies) = failed_event("button", true);
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["data"]["content"], "done");
}

#[test]
fn wrong_provider_command_explains_which_bot_to_choose_once_ephemerally() {
    isolated(async {
        let rig = Rig::new().await;
        let denied = rig
            .invoke(&data(ProviderKind::Codex), "cancel-queued", None)
            .await;
        assert_eq!(denied["allowed"], false);
        let replies = denied["replies"].as_array().unwrap();
        assert_eq!(
            replies.len(),
            1,
            "a rejected command must explain how to retry"
        );
        assert_eq!(replies[0]["type"], 4);
        assert_eq!(replies[0]["data"]["flags"], 68);
        let content = replies[0]["data"]["content"].as_str().unwrap();
        assert!(content.contains("claude"), "{content}");
        assert!(content.contains("/cancel-queued"), "{content}");
        rig.replies.lock().unwrap().clear();
        let allowed = rig.invoke(&data(ProviderKind::Claude), "model", None).await;
        assert_eq!(allowed["allowed"], true);
        assert_eq!(allowed["replies"], json!([]));
    });
}

#[poise::command(slash_command, rename = "fixture-defer")]
async fn deferred_command(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    Ok(())
}

#[test]
fn expired_interaction_gets_no_second_callback() {
    isolated(async {
        for (provider, name, thread) in [
            (ProviderKind::Claude, "example-cc", false),
            (ProviderKind::Codex, "example-cdx", false),
            (ProviderKind::Antigravity, "example-ag", true),
        ] {
            let network = Network {
                reject_ack: true,
                thread,
                payload: true,
                ..Default::default()
            };
            let mut rig = Rig::network(name, network).await;
            rig.extra = Some(deferred_command);
            let result = rig.invoke(&data(provider), "fixture-defer", None).await;
            let replies = result["replies"].as_array().unwrap();
            assert_eq!(replies[0]["type"], 5);
            assert_eq!(replies.len(), 1, "{name}: {replies:?}");
        }
    });
}

#[poise::command(slash_command, rename = "fixture-error")]
async fn failing_command(_ctx: Context<'_>) -> Result<(), Error> {
    let cause = anyhow::anyhow!("디스크가 가득 찼습니다");
    Err(cause.context("작업 폴더를 만들지 못했습니다").into())
}

#[poise::command(slash_command, rename = "fixture-argument")]
async fn parsing_command(_ctx: Context<'_>, emoji: serenity::EmojiId) -> Result<(), Error> {
    Err(emoji.to_string().into())
}

#[poise::command(slash_command, rename = "fixture-panic")]
async fn panicking_command(_ctx: Context<'_>) -> Result<(), Error> {
    panic!("command fixture")
}

#[test]
fn provider_command_errors_show_their_cause_and_guidance() {
    isolated(async {
        use crate::services::provider::registry::fixture::LIMITED_DESCRIPTOR;
        let mut limited = data(ProviderKind::Claude);
        Arc::get_mut(&mut limited.shared)
            .unwrap()
            .runtime_ports
            .provider_descriptor = |_| Ok(&LIMITED_DESCRIPTOR);
        limited.shared.settings.write().await.owner_user_id = Some(42);
        let rig = Rig::network(
            "example-cc",
            Network {
                thread: true,
                payload: true,
                ..Network::default()
            },
        )
        .await;
        let result = rig
            .invoke_inner(&limited, "resume", Some(("session_id", "previous")), false)
            .await;
        let public =
            crate::domain::provider::ProviderCatalogEntry::from_descriptor(&LIMITED_DESCRIPTOR);
        let replies = result["replies"].as_array().unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            replies[0]["data"]["content"],
            public.resume_unavailable_reason.unwrap()
        );
        assert_eq!(result["messages"], json!([]));
        let data = data(ProviderKind::Claude);
        type BuildCommand = fn() -> poise::Command<Data, Error>;
        let commands: [(BuildCommand, _, _, _); 3] = [
            (
                failing_command,
                "fixture-error",
                None,
                "작업 폴더를 만들지 못했습니다: 디스크가 가득 찼습니다",
            ),
            (
                parsing_command,
                "fixture-argument",
                Some(("emoji", "셋")),
                "입력값 `셋`을 읽지 못했어요. `/help`",
            ),
            (
                panicking_command,
                "fixture-panic",
                None,
                "내부 오류로 명령이 중단됐어요. 잠시 뒤 다시 시도",
            ),
        ];
        let mut missing = Vec::new();
        for (command, name, argument, expected) in commands {
            let mut rig = Rig::new().await;
            rig.extra = Some(command);
            let response = rig.invoke_inner(&data, name, argument, false).await;
            let replies = response["replies"].as_array().unwrap();
            if !matches!(replies.as_slice(), [reply] if reply["data"].to_string().contains(expected))
            {
                missing.push((name, expected, replies.clone()));
            }
        }
        assert!(missing.is_empty(), "{missing:#?}");
    });
}

#[test]
fn registered_skill_autocomplete_filters_caps_and_hides_unauthorized_results() {
    isolated(async {
        let rig = Rig::new().await;
        let data = data(ProviderKind::Claude);
        data.shared.settings.write().await.owner_user_id = Some(42);
        *data.shared.skills_cache.write().await = (0..30)
            .map(|n| (format!("build-{n:02}"), "설명".repeat(80)))
            .collect();
        let results = rig.invoke(&data, "skill", Some(("skill", "BUILD-0"))).await;
        let choices = results["choices"].as_array().unwrap();
        assert_eq!(choices.len(), 10);
        assert_eq!(choices[0]["value"], "build-00");
        assert!(
            choices
                .iter()
                .all(|choice| choice["name"].as_str().unwrap().chars().count() <= 100)
        );
        let all = rig.invoke(&data, "skill", Some(("skill", ""))).await;
        assert_eq!(all["choices"].as_array().unwrap().len(), 25);
        let empty = rig.invoke(&data, "skill", Some(("skill", "missing"))).await;
        assert_eq!(empty["choices"], json!([]));
        data.shared.settings.write().await.owner_user_id = Some(7);
        let unauthorized = rig.invoke(&data, "skill", Some(("skill", ""))).await;
        assert_eq!(unauthorized["choices"], json!([]));
        data.shared.settings.write().await.allowed_user_ids.push(42);
        let allowed_user = rig
            .invoke(&data, "skill", Some(("skill", "build-00")))
            .await;
        assert_eq!(allowed_user["choices"].as_array().unwrap().len(), 1);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let mut skills: Vec<_> = (0..30)
            .map(|n| (format!("a-{n:02}"), "read this".into()))
            .collect();
        skills.extend([
            ("x-relay".into(), "value contains".into()),
            ("relay-scan".into(), "prefix".into()),
            ("restart-scan".into(), "prefix".into()),
        ]);
        *data.shared.skills_cache.write().await = skills;
        let result = rig.invoke(&data, "skill", Some(("skill", "re"))).await;
        let choices = result["choices"].as_array().unwrap();
        assert_eq!(choices.len(), 25);
        let values: Vec<_> = choices
            .iter()
            .map(|c| c["value"].as_str().unwrap())
            .collect();
        assert_eq!(
            &values[..6],
            &[
                "relay-scan",
                "restart-scan",
                "x-relay",
                "stop",
                "a-00",
                "a-01"
            ]
        );
        assert!(
            rig.replies.lock().unwrap().is_empty(),
            "autocomplete must not send messages"
        );
    });
}

async fn session(data: &Data, channel: u64, path: &str) {
    data.shared.core.lock().await.sessions.insert(
        ChannelId::new(channel),
        DiscordSession {
            session_id: None,
            memento_context_loaded: false,
            selector_generation: 0,
            memento_reflected: false,
            current_path: Some(path.into()),
            history: Vec::new(),
            pending_uploads: Vec::new(),
            cleared: false,
            channel_id: Some(channel),
            channel_name: None,
            category_name: None,
            last_active: tokio::time::Instant::now(),
            worktree: None,
            born_generation: 0,
        },
    );
}

#[test]
fn registered_cwd_autocomplete_only_shows_the_authorized_current_channel() {
    isolated(async {
        let rig = Rig::new().await;
        let data = data(ProviderKind::Claude);
        data.shared.settings.write().await.owner_user_id = Some(42);
        session(&data, discord_mock::CHANNEL_ID, "/work/현재-작업").await;
        session(&data, discord_mock::CHANNEL_ID + 1, "/work/other-private").await;
        let found = rig
            .invoke(&data, "resume", Some(("cwd", "/work/현재")))
            .await;
        assert_eq!(found["choices"].as_array().unwrap().len(), 1);
        assert_eq!(found["choices"][0]["value"], "/work/현재-작업");
        assert!(
            found["choices"][0]["name"]
                .as_str()
                .unwrap()
                .contains("현재-작업")
        );
        let codex_rig = Rig::new_for_channel("example-cdx").await;
        let codex = Data {
            shared: data.shared.clone(),
            token: data.token.clone(),
            provider: ProviderKind::Codex,
        };
        let codex_path = codex_rig
            .invoke(&codex, "resume", Some(("cwd", "현재")))
            .await;
        assert_eq!(codex_path["choices"][0]["value"], "/work/현재-작업");
        for partial in ["other-private", "missing"] {
            let empty = rig.invoke(&data, "resume", Some(("cwd", partial))).await;
            assert_eq!(empty["choices"], json!([]));
        }
        let all = rig.invoke(&data, "resume", Some(("cwd", ""))).await;
        assert!(all["choices"].as_array().unwrap().len() <= 25);
        session(
            &data,
            discord_mock::CHANNEL_ID,
            &format!("/work/{}", "이".repeat(100)),
        )
        .await;
        let oversized = rig.invoke(&data, "resume", Some(("cwd", ""))).await;
        assert_eq!(
            oversized["choices"],
            json!([]),
            "never truncate a path value"
        );
        session(&data, discord_mock::CHANNEL_ID, "/work/현재-작업").await;
        data.shared.settings.write().await.owner_user_id = Some(7);
        let unauthorized = rig.invoke(&data, "resume", Some(("cwd", ""))).await;
        assert_eq!(unauthorized["choices"], json!([]));
        data.shared.settings.write().await.owner_user_id = Some(42);
        data.shared.core.lock().await.sessions.clear();
        let absent = rig.invoke(&data, "resume", Some(("cwd", ""))).await;
        assert_eq!(absent["choices"], json!([]));
        let ids = rig.invoke(&data, "resume", Some(("session_id", ""))).await;
        assert_eq!(
            ids["choices"],
            json!([]),
            "no database is an empty suggestion list"
        );
    });
}

#[cfg(unix)]
#[test]
fn registered_resume_autocomplete_finds_nameless_hosted_channel_by_row_identity_pg() {
    isolated(hosted_session_catalog());
}

async fn hosted_session_catalog() {
    let database = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("current-worktree");
    let home = root.path().join("claude-home");
    std::fs::create_dir_all(&cwd).unwrap();
    let directory =
        crate::services::claude_tui::transcript_tail::claude_project_dir_candidates_for_cwd(
            &cwd,
            Some(&home),
        )
        .unwrap()
        .remove(0);
    std::fs::create_dir_all(&directory).unwrap();
    for n in 0..30 {
        let id = uuid::Uuid::from_u128(n + 1);
        std::fs::write(
            directory.join(format!("{id}.jsonl")),
            format!("{{\"type\":\"ai-title\",\"aiTitle\":\"작업-{n:02}\"}}\n"),
        )
        .unwrap();
    }
    let registry = Arc::new(crate::new_registry());
    let shared = command_runtime_with_registry(pool.clone(), &registry, ProviderKind::Claude);
    registry.register("claude".into(), shared.clone()).await;
    let data = Data {
        shared,
        token: "fixture-token".into(),
        provider: ProviderKind::Claude,
    };
    data.shared.settings.write().await.owner_user_id = Some(42);
    session(&data, discord_mock::CHANNEL_ID, cwd.to_str().unwrap()).await;
    data.shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&ChannelId::new(discord_mock::CHANNEL_ID))
        .unwrap()
        .channel_name = Some("example-cc".into());
    let key = crate::services::chat::adk_session::build_adk_session_key(
        &data.shared,
        ChannelId::new(discord_mock::CHANNEL_ID),
        &data.provider,
        None,
    )
    .await
    .unwrap();
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("resume-autocomplete-node"),
        &[(discord_mock::CHANNEL_ID, "resume-autocomplete-node")],
    );
    crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_hashed(
        &pool,
        &key,
        discord_mock::CHANNEL_ID,
        &data.shared.token_hash,
        None,
    )
    .await;
    sqlx::query("UPDATE sessions SET cwd = $2, status = 'disconnected' WHERE session_key = $1")
        .bind(&key)
        .bind(cwd.to_str().unwrap())
        .execute(&pool)
        .await
        .unwrap();
    data.shared.core.lock().await.sessions.clear();
    let channel = ChannelId::new(discord_mock::CHANNEL_ID);
    assert!(
        crate::services::chat::adk_session::build_adk_session_key(
            &data.shared,
            channel,
            &data.provider,
            None
        )
        .await
        .is_none()
    );
    assert_eq!(
        crate::services::chat::session_locator::current_row(
            &pool,
            &data.shared.token_hash,
            &data.provider,
            channel.get()
        )
        .await
        .unwrap()
        .unwrap()
        .1,
        key
    );
    let rig = Rig::new().await;
    let target = "claude|fed00000-0000-0000-0000-000000000001";
    crate::services::session_resume::catalog::scope_claude_home_for_tests(home, async {
        let prefix = rig
            .invoke(&data, "resume", Some(("session_id", "작업-0")))
            .await;
        let choices = prefix["choices"].as_array().unwrap();
        assert_eq!(choices.len(), 10);
        assert!(choices.iter().all(|choice| {
            choice["value"]
                .as_str()
                .and_then(|value| value.strip_prefix("claude|"))
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
        }));
        let all = rig.invoke(&data, "resume", Some(("session_id", ""))).await;
        assert_eq!(all["choices"].as_array().unwrap().len(), 25);
        let empty = rig
            .invoke(&data, "resume", Some(("session_id", "missing")))
            .await;
        assert_eq!(empty["choices"], json!([]));
        for n in 0..30 {
            let id = uuid::Uuid::from_u128(n + 1);
            std::fs::write(
                directory.join(format!("{id}.jsonl")),
                "{\"type\":\"ai-title\",\"aiTitle\":\"fed details\"}\n",
            )
            .unwrap();
        }
        let transcript = directory.join("fed00000-0000-0000-0000-000000000001.jsonl");
        std::fs::write(
            &transcript,
            "{\"type\":\"ai-title\",\"aiTitle\":\"older target\"}\n",
        )
        .unwrap();
        filetime::set_file_mtime(
            &transcript,
            filetime::FileTime::from_system_time(
                std::time::SystemTime::now() - std::time::Duration::from_secs(86_400),
            ),
        )
        .unwrap();
        let preferred = rig
            .invoke(&data, "resume", Some(("session_id", "fed")))
            .await;
        assert_eq!(
            preferred["choices"][0]["value"], target,
            "an older matching ID must outrank 30 matching titles before truncation"
        );
        assert_eq!(preferred["choices"].as_array().unwrap().len(), 25);
        filetime::set_file_mtime(
            &transcript,
            filetime::FileTime::from_system_time(
                std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86_400),
            ),
        )
        .unwrap();
        let expired = rig
            .invoke(&data, "resume", Some(("session_id", "fed")))
            .await;
        assert!(
            expired["choices"]
                .as_array()
                .unwrap()
                .iter()
                .all(|choice| choice["value"] != target)
        );
    })
    .await;
    drop(data);
    drop(registry);
    pool.close().await;
    database.drop().await;
}

#[test]
fn restricted_bot_is_silent_for_slash_commands_outside_its_channels() {
    isolated(async {
        for (thread, payload, failed) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, false),
            (false, false, true),
        ] {
            let network = Network {
                thread,
                payload,
                failed,
                ..Default::default()
            };
            let rig = Rig::network("example-cc", network).await;
            let data = data(ProviderKind::Claude);
            data.shared.settings.write().await.owner_user_id = Some(42);
            data.shared.settings.write().await.allowed_channel_ids =
                vec![discord_mock::CHANNEL_ID + 20];
            let denied = rig.invoke(&data, "model", None).await;
            assert_eq!(denied["allowed"], false);
            assert_eq!(denied["replies"], json!([]));
            let choices = rig.invoke(&data, "skill", Some(("skill", ""))).await;
            assert_eq!(choices, Value::Null);
            if thread {
                data.shared.settings.write().await.allowed_channel_ids =
                    vec![discord_mock::CHANNEL_ID + 10];
                let allowed = rig.invoke(&data, "model", None).await;
                assert_eq!(allowed["allowed"], true);
            }
        }
    });
}

#[test]
fn restricted_bot_is_silent_for_components_and_modals_outside_its_channels() {
    isolated(async {
        let rig = Rig::new().await;
        let data = data(ProviderKind::Claude);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let mut user = serenity::User::default();
        user.id = serenity::UserId::new(42);
        let common = json!({
            "id": "7678009", "application_id": discord_mock::BOT_ID.to_string(),
            "guild_id": "96326000999", "channel_id": discord_mock::CHANNEL_ID.to_string(),
            "user": user, "token": "fixture-token", "version": 1, "locale": "ko",
            "entitlements": [], "attachment_size_limit": 8388608,
            "message": discord_mock::history_message_json(7678003, "", true),
        });
        let mut component = common.clone();
        component["data"] = json!({"custom_id": "sidecar:connect", "component_type": 2});
        let mut modal = common;
        modal["data"] = json!({"custom_id": "a2m:unknown", "components": []});
        let events = [
            serenity::Interaction::Component(serde_json::from_value(component).unwrap()),
            serenity::Interaction::Modal(serde_json::from_value(modal).unwrap()),
        ]
        .map(|interaction| serenity::FullEvent::InteractionCreate { interaction });
        for (channel, answered) in [
            (discord_mock::CHANNEL_ID + 20, 0),
            (discord_mock::CHANNEL_ID, 1),
        ] {
            data.shared.settings.write().await.allowed_channel_ids = vec![channel];
            for event in &events {
                rig.replies.lock().unwrap().clear();
                Box::pin(crate::receive::handle_event(&rig.ctx, event, &data))
                    .await
                    .unwrap();
                assert_eq!(rig.replies.lock().unwrap().len(), answered);
            }
        }
    });
}

#[path = "slash_command_tests/usage_footer_tests.rs"]
mod usage_footer_tests;

const EFFORT_LEVELS: [&str; 6] = ["low", "medium", "high", "xhigh", "max", "ultra"];

fn effort_fixture(work: impl std::future::Future<Output = ()>) {
    let _hosting = crate::services::provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::services::provider_hosting::install_provider_hosting_config(
                &crate::config::Config::default(),
            );
        }
    }
    let _restore = Restore;
    isolated(async {
        let home = tempfile::tempdir().unwrap();
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let _home = set("CODEX_HOME", home.path());
        let _config = set("AGENTDESK_CONFIG", &home.path().join("missing.yaml"));
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let _hosts = crate::config::session_hosts::force_for_test(
            Some(&local),
            &[(discord_mock::CHANNEL_ID, &local)],
        );
        let levels = |count: usize| -> Vec<Value> {
            let listed = EFFORT_LEVELS[..count].iter();
            listed.map(|effort| json!({"effort": effort})).collect()
        };
        let models = json!({"models": [
            {"slug": "gpt-6-astra", "supported_reasoning_levels": levels(6)},
            {"slug": "gpt-6-luna", "supported_reasoning_levels": levels(5)},
            {"slug": "gpt-5.5", "supported_reasoning_levels": levels(4)},
        ]});
        std::fs::write(home.path().join("models_cache.json"), models.to_string()).unwrap();
        let mut config = crate::config::Config::default();
        for provider in ["claude", "codex"] {
            let hosted = crate::config::ProviderConfig {
                tui_hosting: Some(true),
                runtime: Some("tui".into()),
                ..Default::default()
            };
            config.providers.insert(provider.into(), hosted);
        }
        crate::services::provider_hosting::install_provider_hosting_config(&config);
        work.await;
    });
}

impl Rig {
    fn forget(&self) {
        for seen in [&self.replies, &self.messages] {
            seen.lock().unwrap().clear();
        }
        self.writes.lock().unwrap().clear();
    }

    async fn effort_choices(&self, data: &Data, typed: &str) -> Vec<String> {
        self.forget();
        let found = self.invoke(data, "effort", Some(("level", typed))).await;
        let choices = found["choices"].as_array().unwrap().iter();
        choices
            .map(|choice| {
                assert_eq!(choice["name"], choice["value"]);
                choice["value"].as_str().unwrap().to_string()
            })
            .collect()
    }

    async fn effort(&self, data: &Data, level: &str) -> String {
        self.forget();
        let focused = Some(("level", level));
        let ran = self.invoke_inner(data, "effort", focused, false).await;
        assert_eq!(ran["allowed"], true);
        let said = ran["messages"].as_array().unwrap().last().cloned();
        said.expect("the command answers")["content"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

async fn effort_state(data: &Data) -> (Option<String>, Option<String>) {
    let key = discord_mock::CHANNEL_ID.to_string();
    let settings = data.shared.settings.read().await;
    let stored = crate::services::chat::settings::load_bot_settings(&data.token);
    (
        settings.channel_effort_levels.get(&key).cloned(),
        stored.channel_effort_levels.get(&key).cloned(),
    )
}

fn with_default<'a>(levels: &[&'a str]) -> Vec<&'a str> {
    levels.iter().copied().chain(["기본값"]).collect()
}

fn effort_model(data: &Data, model: &str) {
    let channel = ChannelId::new(discord_mock::CHANNEL_ID);
    let models = &data.shared.overrides.model_overrides;
    models.insert(channel, model.into());
}

#[test]
fn effort_suggestions_and_command_agree_on_each_codex_model_pg() {
    effort_fixture(async {
        let database = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = database.connect_and_migrate().await;
        let rig = Rig::new_for_channel("example-cdx").await;
        let data = Data {
            shared: crate::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            )),
            ..data(ProviderKind::Codex)
        };
        data.shared.settings.write().await.owner_user_id = Some(42);
        effort_model(&data, "gpt-6-luna");
        let said = rig.effort(&data, "ultra").await;
        assert_eq!(
            said,
            "추론 강도를 바꾸지 않았어요. 이 채널에서는 추론 강도 `ultra`를 지원하지 않아요. 모델은 그대로 둬요."
        );
        assert_eq!(effort_state(&data).await, (None, None));
        let model = data
            .shared
            .overrides
            .model_overrides
            .get(&ChannelId::new(discord_mock::CHANNEL_ID));
        assert_eq!(
            model.map(|model| model.clone()).as_deref(),
            Some("gpt-6-luna")
        );

        effort_model(&data, "gpt-6-astra");
        let said = rig.effort(&data, "ultra").await;
        assert!(said.contains("추론 강도를 `ultra`로 저장했어요."), "{said}");
        assert!(
            said.contains("다음에 Codex TUI를 시작할 때 적용돼요."),
            "{said}"
        );
        let ultra = Some("ultra".to_string());
        assert_eq!(effort_state(&data).await, (ultra.clone(), ultra));
        let read = crate::services::chat::actions::channel_model_and_effort;
        let channel = ChannelId::new(discord_mock::CHANNEL_ID);
        let (_, launched) = read(&data.shared, &ProviderKind::Codex, channel).await;
        assert_eq!(
            launched.as_deref(),
            Some("ultra"),
            "the level a launch reads"
        );
        let said = rig.effort(&data, "ultra").await;
        assert!(said.contains("이미 `ultra`"), "{said}");

        for (model, count) in [
            ("gpt-6-astra", 6),
            ("gpt-6-luna", 5),
            ("gpt-5.5", 4),
            ("unlisted", 0),
        ] {
            effort_model(&data, model);
            let offered = rig.effort_choices(&data, "").await;
            assert_eq!(
                offered,
                with_default(&EFFORT_LEVELS[..count]),
                "{model}: suggested levels"
            );
            for level in EFFORT_LEVELS {
                let before = effort_state(&data).await;
                let said = rig.effort(&data, level).await;
                if offered.iter().any(|offer| offer == level) {
                    assert!(!said.contains("바꾸지 않았어요"), "{model}/{level}: {said}");
                    let saved = Some(level.to_string());
                    assert_eq!(effort_state(&data).await, (saved.clone(), saved));
                } else {
                    assert!(
                        said.starts_with("추론 강도를 바꾸지 않았어요."),
                        "{model}/{level}: {said}"
                    );
                    assert_eq!(effort_state(&data).await, before, "{model}/{level}");
                }
            }
        }
        let held = Some("xhigh".to_string());
        assert_eq!(effort_state(&data).await, (held.clone(), held));
        effort_model(&data, "gpt-6-luna");
        assert_eq!(
            rig.effort_choices(&data, "M").await,
            with_default(&["medium", "max"])
        );
        assert_eq!(
            rig.effort_choices(&data, "x").await,
            with_default(&["xhigh"])
        );
        assert_eq!(rig.effort_choices(&data, "u").await, with_default(&[]));
        effort_model(&data, "gpt-6-astra");
        assert_eq!(
            rig.effort_choices(&data, "u").await,
            with_default(&["ultra"])
        );
        let before = effort_state(&data).await;
        for typed in ["ultracode", "@everyone", "HIGH!", ""] {
            let said = rig.effort(&data, typed).await;
            assert!(said.contains("알 수 없는 추론 강도"), "{typed}: {said}");
            assert!(typed.is_empty() || !said.contains(typed), "{said}");
            assert_eq!(effort_state(&data).await, before, "{typed}");
        }
        data.shared.settings.write().await.owner_user_id = Some(7);
        assert!(rig.effort_choices(&data, "").await.is_empty());
        pool.close().await;
        database.drop().await;
    });
}

#[cfg(unix)]
#[test]
fn claude_ultra_follows_the_capability_the_launch_cli_reports() {
    use crate::services::claude::capability_probe::tests::{answer, stand_in};
    effort_fixture(async {
        let rig = Rig::new_for_channel("example-cc").await;
        let data = data(ProviderKind::Claude);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let dir = tempfile::tempdir().unwrap();
        let claude = stand_in(dir.path(), &answer(true, true, true));
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let _bin = set("AGENTDESK_CLAUDE_PATH", &claude);
        let five = with_default(&EFFORT_LEVELS[..5]);

        effort_model(&data, "claude-opus-4-8");
        assert_eq!(rig.effort_choices(&data, "").await, five);
        let said = rig.effort(&data, "ultra").await;
        assert!(said.contains("확인하지 못했어요"), "{said}");
        assert_eq!(effort_state(&data).await, (None, None));
        assert!(!dir.path().join("runs").exists(), "nothing was run");

        session(
            &data,
            discord_mock::CHANNEL_ID,
            dir.path().to_str().unwrap(),
        )
        .await;
        assert_eq!(
            rig.effort_choices(&data, "h").await,
            with_default(&["high"])
        );
        assert!(!dir.path().join("runs").exists(), "ultra was not at stake");
        assert_eq!(
            rig.effort_choices(&data, "").await,
            with_default(&EFFORT_LEVELS)
        );
        assert_eq!(
            rig.effort_choices(&data, "u").await,
            with_default(&["ultra"])
        );
        let said = rig.effort(&data, "ultra").await;
        assert!(said.contains("추론 강도를 `ultra`로 저장했어요."), "{said}");
        let ultra = Some("ultra".to_string());
        assert_eq!(effort_state(&data).await, (ultra.clone(), ultra.clone()));
        let runs = std::fs::read_to_string(dir.path().join("runs")).unwrap();
        assert!(runs.contains("--model\nclaude-opus-4-8\n"), "{runs}");

        std::fs::write(dir.path().join("answer"), answer(true, false, false)).unwrap();
        effort_model(&data, "claude-haiku-4-5");
        assert_eq!(rig.effort_choices(&data, "").await, five);
        assert_eq!(rig.effort_choices(&data, "u").await, with_default(&[]));
        let said = rig.effort(&data, "ultra").await;
        assert!(said.contains("ultra를 지원하지 않아"), "{said}");
        assert_eq!(effort_state(&data).await, (ultra.clone(), ultra));
    });
}

#[cfg(unix)]
fn record_agy_models(channel: u64, opening: &str, families: &[&str], ids: &[&str]) {
    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::db::dispatched_sessions::hosted_execution::test_support;
    use crate::services::agy_acp::relay::launch::RelayLaunch;
    use crate::services::agy_acp::relay::{Action, Direction, Record, steering_tests};
    let root = crate::config::runtime_root().unwrap();
    let mut owner = test_support::owner(&channel.to_string());
    owner.provider = "antigravity".into();
    let plan = crate::services::agy_acp::plan::RecordedStdio {
        logical_channel: channel,
        core: Some(crate::services::agy_acp::plan::RelayCore {
            endpoint: crate::services::hosted_launch::HostedLaunchEndpoint {
                execution_node: owner.owner_node.clone(),
                config_key: "test".into(),
                socket_addr: "/tmp/hosted-test.sock".into(),
                session_name: "test".into(),
            },
            witness: Some(crate::services::session_host::ServerWitness::for_test(1)),
        }),
        owner,
        identity: SessionIdentityKind::DiscordChannel,
        execution_nonce: uuid::Uuid::new_v4(),
    };
    let provider = crate::services::agy_acp::lifecycle_tests::fake_launch(&root, "pending");
    let entry = std::path::Path::new("/bin/false");
    let launch =
        RelayLaunch::prepare(&root.join("ar"), plan, &provider, "test".into(), entry).unwrap();
    let session = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
    let named = |key: &str, ids: &[&str]| -> Vec<_> {
        let entries = ids.iter();
        entries
            .map(|id| json!({key: id, "name": format!("Name {id}")}))
            .collect()
    };
    let exchanges = [
        (
            "initialize",
            json!({"protocolVersion": 1, "agentCapabilities": {}}),
        ),
        (
            "session/new",
            json!({
                "sessionId": session,
                "configOptions": [{"id": "model", "type": "select", "currentValue": opening, "options": named("value", families)}],
                "models": {"availableModels": named("modelId", ids)},
            }),
        ),
    ];
    steering_tests::fixture_log_observed(launch.dir(), launch.header(), |append| {
        for (index, (method, result)) in exchanges.into_iter().enumerate() {
            let id = index as u64 + 1;
            let body = json!({"kind": "recorded_setup", "id": id, "method": method});
            let cause = append(Record::Intent { epoch: 1, body }, None).start;
            let raw = |frame: Value| format!("{frame}\n").into_bytes();
            let action = Action {
                key: format!("setup:{id}"),
                cause,
                members: Vec::new(),
                direction: Direction::Request,
                rpc_id: Some(id.into()),
                raw: raw(
                    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {"sessionId": session}}),
                ),
            };
            append(Record::Accepted { epoch: 1, action }, None);
            let reply = raw(json!({"jsonrpc": "2.0", "id": id, "result": result}));
            append(
                Record::Inbound {
                    tool_images: Value::Null,
                    terminal_at: None,
                    raw: reply,
                },
                None,
            );
        }
    });
}

#[cfg(unix)]
#[test]
fn agy_model_and_effort_choices_come_from_the_recorded_opening() {
    use crate::domain::ids::{MessageId, UserId};
    use crate::services::chat::actions::channel_settings::{AFTER_REPLY, NEXT};
    use crate::services::provider::CancelToken;

    effort_fixture(async {
        let rig = Rig::new_for_channel("example-ag").await;
        let data = data(ProviderKind::Antigravity);
        data.shared.settings.write().await.owner_user_id = Some(42);
        assert_eq!(rig.effort_choices(&data, "").await, with_default(&[]));
        rig.forget();
        let families = [
            "gemini-4-neon",
            "gemini-pro-orchestrator",
            "claude-opus-5-5",
        ];
        let ids = [
            "gemini-4-neon-high",
            "gemini-4-neon-xhigh",
            "gemini-4-neon-low",
            "gemini-pro-orchestrator",
            "claude-opus-5-5-low",
            "claude-opus-5-5-high",
        ];
        record_agy_models(discord_mock::CHANNEL_ID, families[0], &families, &ids);
        record_agy_models(41, families[2], &families, &ids);

        let picker = rig.invoke(&data, "model", None).await;
        let card = &picker["replies"][0]["data"];
        let rows = card["components"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let menu = &rows[0]["components"][0];
        assert_eq!(
            menu["custom_id"],
            format!(
                "agentdesk:model-picker:{}:antigravity",
                discord_mock::CHANNEL_ID
            )
        );
        let options: Vec<_> = menu["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["value"].as_str().unwrap())
            .collect();
        assert_eq!(options, ids);

        let neon = with_default(&["low", "high", "xhigh"]);
        assert_eq!(rig.effort_choices(&data, "").await, neon, "opening model");
        for (model, offered) in [
            ("claude-opus-5-5-low", with_default(&["low", "high"])),
            ("gemini-pro-orchestrator", with_default(&[])),
            ("gemini-4-neon", neon),
        ] {
            effort_model(&data, model);
            assert_eq!(rig.effort_choices(&data, "").await, offered, "{model}");
        }
        let said = rig.effort(&data, "xhigh").await;
        assert!(said.contains(NEXT), "{said}");
        let read = crate::services::chat::actions::channel_model_and_effort;
        let channel = ChannelId::new(discord_mock::CHANNEL_ID);
        let provider = ProviderKind::Antigravity;
        let (_, launched) = read(&data.shared, &provider, channel).await;
        assert_eq!(launched.as_deref(), Some("xhigh"));
        effort_model(&data, "claude-opus-5-5");
        let before = effort_state(&data).await;
        let said = rig.effort(&data, "xhigh").await;
        assert!(said.starts_with("추론 강도를 바꾸지 않았어요."), "{said}");
        assert_eq!(effort_state(&data).await, before);
        let (_, launched) = read(&data.shared, &provider, channel).await;
        assert_eq!(launched, None);
        assert!(
            data.shared
                .mailbox(channel)
                .try_start_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(42),
                    MessageId::new(channel.get() + 1),
                )
                .await
        );
        let said = rig.effort(&data, "low").await;
        assert!(said.contains(AFTER_REPLY), "{said}");
    });
}

const NEON_MEDIUM: &str = "gemini-4-neon-medium";

async fn agy_launch_after_effort_low(data: &Data, channel: ChannelId) -> [Option<String>; 2] {
    use crate::services::chat::actions::{channel_model_and_effort, update_channel_effort};
    let (shared, provider) = (&data.shared, &data.provider);
    update_channel_effort(shared, &data.token, channel, provider, "low")
        .await
        .unwrap();
    channel_model_and_effort(shared, provider, channel)
        .await
        .into()
}

#[test]
fn agy_graded_model_chosen_after_effort_wins_over_saved_and_parent_effort() {
    use crate::services::chat::actions::channel_model_and_effort;
    use crate::services::chat::actions::model_options::persist_model_picker_notice;

    effort_fixture(async {
        let data = data(ProviderKind::Antigravity);
        let ids = ["gemini-4-neon-low", NEON_MEDIUM];
        record_agy_models(41, "gemini-4-neon", &["gemini-4-neon"], &ids);
        let [parent, thread] = [8109120, 8109121].map(ChannelId::new);
        crate::services::channel_roles::config_projection::remember_thread_parent(thread, parent);
        let low = Some("low".to_string());
        assert_eq!(agy_launch_after_effort_low(&data, parent).await[1], low);
        let inheriting = ChannelId::new(8109123);
        crate::services::channel_roles::config_projection::remember_thread_parent(
            inheriting, parent,
        );
        let notice = persist_model_picker_notice(
            &data.shared,
            &data.token,
            inheriting,
            &data.provider,
            Some(Some(NEON_MEDIUM.to_string())),
        )
        .await
        .unwrap();
        assert!(
            notice.contains("추론 강도 대신 모델 이름의 등급"),
            "{notice}"
        );
        for _ in ["first pick", "same model again"] {
            assert_eq!(agy_launch_after_effort_low(&data, thread).await[1], low);
            let (shared, provider) = (&data.shared, &data.provider);
            let model = Some(Some(NEON_MEDIUM.to_string()));
            let notice = persist_model_picker_notice(shared, &data.token, thread, provider, model)
                .await
                .unwrap();
            assert!(
                notice.contains("추론 강도를 지우고 모델 이름의 등급"),
                "{notice}"
            );
            assert_eq!(
                channel_model_and_effort(shared, provider, thread).await,
                (Some(NEON_MEDIUM.into()), None)
            );
        }
        let saved = crate::services::chat::settings::load_bot_settings(&data.token);
        let levels = saved.channel_effort_levels;
        assert_eq!(levels.get(&parent.to_string()), low.as_ref());
        assert_eq!(levels.get(&thread.to_string()), None);
    });
}

#[test]
fn transient_channel_lookup_failure_asks_to_retry_instead_of_switching_bots() {
    isolated(async {
        let rig = Rig::network(
            "example-cc",
            Network {
                failed: true,
                ..Default::default()
            },
        )
        .await;
        let result = rig.invoke(&data(ProviderKind::Claude), "model", None).await;
        assert_eq!(result["allowed"], false);
        let replies = result["replies"].as_array().unwrap();
        assert_eq!(replies.len(), 1);
        let content = replies[0]["data"]["content"].as_str().unwrap();
        assert!(content.contains("확인하지 못했어요"), "{content}");
        assert!(!content.contains("선택해"), "{content}");
        assert_eq!(replies[0]["data"]["flags"], 68);
    });
}

fn request_uri_is_webhook(url: &str) -> bool {
    url.contains("/webhooks/")
}

#[cfg(unix)]
#[path = "slash_command_tests/cancel_queued_tests.rs"]
mod cancel_queued_tests;

fn bind_command_channel(channel: Value) {
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(json!([{
        "id":"commands", "name":"commands", "channels":{"claude": channel}
    }]))
    .unwrap();
    config.cluster.intake_routing.enabled = true;
    config.cluster.intake_routing.mode = crate::config::ClusterIntakeRoutingMode::Enforce;
    crate::config_live_reload::install(config);
}

fn command_data(pool: sqlx::PgPool) -> Data {
    bind_command_channel(json!({"id": COMMAND_CHANNEL.to_string()}));
    Data {
        shared: crate::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool)),
        ..data(ProviderKind::Claude)
    }
}

const COMMAND_CHANNEL: u64 = 940_487_400_011_417;
const COMMAND_GUILD: u64 = 96_326_000_999;

async fn register_desks(pool: &sqlx::PgPool) {
    register_workers(pool, "desk-B", true).await;
}

async fn register_workers(pool: &sqlx::PgPool, runner: &'static str, both_receive: bool) {
    register_intake_worker_provider("claude");
    for (node, role) in [
        ("desk-A", crate::config::ClusterRole::Hub),
        (runner, crate::config::ClusterRole::Runner),
    ] {
        let mut cfg = crate::config::Config::default();
        cfg.cluster.instance_id = Some(node.into());
        register_boot_for_tests(pool, &cfg, role).await.unwrap();
        if node == "desk-A" || both_receive {
            command_rig(node, false)
                .await
                .ready(&command_data(pool.clone()))
                .await;
        }
    }
}

async fn hold_message_gateway(data: &Data, node: &str) -> crate::db::postgres::AdvisoryLockLease {
    let shared_by_both_nodes = crate::config::snapshot().unwrap();
    let mut config = (*shared_by_both_nodes).clone();
    config.cluster.instance_id = Some(node.into());
    crate::config_live_reload::install(config);
    let pool = data.shared.pg_pool.as_ref().unwrap();
    let lease = crate::connect::routine_gateway_for_test(pool, &data.shared.token_hash).await;
    crate::config_live_reload::install((*shared_by_both_nodes).clone());
    lease
}

async fn command_rig(node: &'static str, reject_ack: bool) -> Rig {
    let network = Network {
        reject_ack,
        payload: true,
        failed: true,
        ..Default::default()
    };
    let mut rig = Rig::network("example-cc", network).await;
    rig.node = Some(node);
    rig
}

#[test]
fn node_picker_returns_only_to_the_opener_after_gateway_handoff_pg() {
    isolated(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        register_desks(&pool).await;
        let data = command_data(pool.clone());
        data.shared.settings.write().await.owner_user_id = Some(42);
        let _local = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            "desk-B".as_ref(),
        );
        let lease = hold_message_gateway(&data, "desk-B").await;
        let opener = command_rig("desk-B", false).await;
        let opened = opener.invoke(&data, "node", None).await;
        let card = &opened["messages"][0]["components"][0]["components"];
        let picker = card
            .as_array()
            .unwrap()
            .iter()
            .find_map(|row| row["components"][0]["custom_id"].as_str())
            .unwrap();
        lease.unlock().await.unwrap();
        let lease = hold_message_gateway(&data, "desk-A").await;
        let leader = command_rig("desk-A", false).await;
        let mut user = serenity::User::default();
        user.id = serenity::UserId::new(42);
        let mut channel = opener.payload.clone();
        channel["id"] = json!(COMMAND_CHANNEL.to_string());
        let id = (chrono::Utc::now().timestamp_millis() as u64 - 1_420_070_400_000) << 22;
        let event = Interaction::Component(
            serde_json::from_value(json!({
                "id":id.to_string(),"application_id":discord_mock::BOT_ID.to_string(),
                "guild_id":COMMAND_GUILD.to_string(),"channel_id":COMMAND_CHANNEL.to_string(),
                "channel":channel,"user":user,"token":"fixture-token","version":1,"locale":"ko",
                "entitlements":[],"attachment_size_limit":8388608,
                "message":discord_mock::history_message_json(7678003,"",true),
                "data":{"custom_id":picker,"component_type":3,"values":["removed-node"]}
            }))
            .unwrap(),
        );
        let standby = CommandBot::new(
            Arc::new(crate::new_registry()),
            ClusterRuntime::test_node("desk-A", true),
            serenity::GuildId::new(COMMAND_GUILD),
            Some(pool.clone()),
        );
        standby.receive(&leader.ctx, &event).await;
        assert!(leader.replies.lock().unwrap().is_empty());
        opener
            .command_bot(&data)
            .await
            .receive(&opener.ctx, &event)
            .await;
        assert_eq!(opener.replies.lock().unwrap().last().unwrap()["type"], 6);
        assert!(
            opener
                .messages
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .to_string()
                .contains("다른 컴퓨터")
        );
        lease.unlock().await.unwrap();
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn message_menus_register_once_and_only_an_allowed_press_is_accepted_once_pg() {
    isolated(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        register_desks(&pool).await;
        let data = command_data(pool.clone());
        let lease = hold_message_gateway(&data, "desk-A").await;
        let rig = command_rig("desk-A", false).await;
        let bot = rig.ready(&data).await;
        let labels = [
            "할 일로 만들기",
            "예약하기",
            "다른 에이전트에게 보내기",
            "다시 보내기",
        ];
        let registered = rig.messages.lock().unwrap().pop().unwrap_or_default();
        let menus: Vec<_> = registered
            .as_array()
            .into_iter()
            .flatten()
            .filter(|command| command["type"] == 3)
            .filter_map(|command| command["name"].as_str())
            .collect();
        assert_eq!(menus, labels);

        let accepted = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let intake = accepted.clone();
        let app = axum::Router::new().fallback(move |axum::Json(body): axum::Json<Value>| {
            intake.lock().unwrap().push(body);
            std::future::ready(axum::Json(json!({"ok": true})))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let event = |kind: u8, data: Value| {
            let mut user = serenity::User::default();
            user.id = serenity::UserId::new(42);
            let mut channel = rig.payload.clone();
            channel["id"] = json!(COMMAND_CHANNEL.to_string());
            let id = (chrono::Utc::now().timestamp_millis() as u64 - 1_420_070_400_000) << 22;
            serde_json::from_value::<Interaction>(json!({
                "type": kind, "id": id.to_string(), "token": "fixture-token", "version": 1,
                "application_id": discord_mock::BOT_ID.to_string(), "locale": "ko",
                "guild_id": COMMAND_GUILD.to_string(), "channel_id": COMMAND_CHANNEL.to_string(),
                "channel": channel, "entitlements": [],
                "member": {"user": user, "roles": [], "deaf": false, "mute": false, "flags": 0,
                           "permissions": "274877975552"},
                "attachment_size_limit": 8388608, "data": data,
                "message": discord_mock::history_message_json(7678003, "", true),
            }))
            .unwrap()
        };
        let press_on = |label: &str, text: &str, embeds: Value| {
            let mut original = discord_mock::history_message_json(940487400000904, text, false);
            original["author"]["id"] = json!("42");
            original["embeds"] = embeds;
            original["channel_id"] = json!(COMMAND_CHANNEL.to_string());
            event(
                2,
                json!({
                    "id": "7678002", "name": label, "type": 3, "target_id": "940487400000904",
                    "resolved": {"messages": {"940487400000904": original}}
                }),
            )
        };
        let press = |label: &str| press_on(label, "빌드를 다시 봐 줘", json!([]));
        let receive = async |event: Interaction| Box::pin(bot.receive(&rig.ctx, &event)).await;
        let shown = || rig.messages.lock().unwrap().last().unwrap().to_string();
        let pool_for_api = Some(pool.clone());
        adk_engine::services::local_api::with_scoped_for_tests(port, pool_for_api, async {
            data.shared.settings.write().await.owner_user_id = Some(99);
            for label in labels {
                receive(press(label)).await;
                let reply = rig.replies.lock().unwrap().pop().unwrap();
                assert_eq!(reply["type"], 4, "{label}: {reply}");
                assert_eq!(reply["data"]["flags"].as_u64().unwrap_or_default() & 64, 64);
                assert!(reply["data"]["content"].as_str().unwrap().contains("권한"));
                assert!(rig.replies.lock().unwrap().is_empty(), "{label}");
            }
            assert!(accepted.lock().unwrap().is_empty());

            data.shared.settings.write().await.owner_user_id = Some(42);
            receive(press("예약하기")).await;
            let opened = rig.replies.lock().unwrap().pop().unwrap();
            let picker = &opened["data"]["components"][0]["components"][0]["custom_id"];
            let chosen = json!({"custom_id": picker, "component_type": 3, "values": ["30m"]});
            for _ in 0..2 {
                receive(event(3, chosen.clone())).await;
            }
            let scheduled = std::mem::take(&mut *accepted.lock().unwrap());
            assert_eq!(scheduled.len(), 1, "{scheduled:?}");
            assert!(
                scheduled[0]["prompt"]
                    .as_str()
                    .unwrap()
                    .contains("빌드를 다시 봐 줘")
            );
            assert_eq!(
                scheduled[0]["delivery_channel_id"],
                COMMAND_CHANNEL.to_string()
            );
            assert_eq!(scheduled[0]["provider"], "claude");

            rig.replies.lock().unwrap().clear();
            let mut cut_off = rig.command_bot(&data).await;
            cut_off.pool = None;
            let opened_elsewhere = json!({
                "custom_id": "agentdesk:message-menu:gone:1:when",
                "component_type": 3, "values": ["30m"]
            });
            Box::pin(cut_off.receive(&rig.ctx, &event(3, opened_elsewhere))).await;
            let replies = std::mem::take(&mut *rig.replies.lock().unwrap());
            assert_eq!(replies.len(), 1, "{replies:?}");
            assert_eq!(replies[0]["data"]["content"], super::message_menu::PRESS_AGAIN);

            let mut config = (*crate::config::snapshot().unwrap()).clone();
            config.discord.owner_id = Some(42);
            config.integrations.reminders = serde_json::from_value(json!({
                "owner_id": "42", "worker_instance_id": "desk-A", "bridge_path": "/bridge"
            }))
            .unwrap();
            crate::config_live_reload::install(config);
            sqlx::query(
                "INSERT INTO my_task_lists (owner_id, id, name) VALUES ('42', 'l', '할 일')",
            )
            .execute(&pool)
            .await
            .unwrap();
            let long = "가".repeat(2000);
            let embeds = json!([{"title": "", "description": "\n배포 확인\n둘째 줄"}]);
            for (text, embeds, title, kept) in [
                (long.as_str(), json!([]), &long[..4095], long.as_str()),
                ("", embeds, "배포 확인", "둘째 줄"),
            ] {
                receive(press_on("할 일로 만들기", text, embeds)).await;
                assert!(shown().contains("에 넣었어요"), "{}", shown());
                let saved: Value = sqlx::query_scalar(
                    "SELECT desired FROM my_task_commands WHERE desired->>'title' = $1",
                )
                .bind(title)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert!(saved["notes"].as_str().unwrap().contains(kept), "{saved}");
            }

            let steer = async |message: &str| {
                sqlx::query(
                    "INSERT INTO agy_acp_steering VALUES ($1, $2, 't', gen_random_uuid(),
                     gen_random_uuid(), gen_random_uuid(), 'x')",
                )
                .bind(COMMAND_CHANNEL.to_string())
                .bind(message)
                .execute(&pool)
                .await
                .unwrap();
            };
            let resend = async || {
                receive(press("다시 보내기")).await;
                let cards: i64 = sqlx::query_scalar("SELECT count(*) FROM discord_chat_cards")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                (shown(), cards)
            };
            steer("940487400000904").await;
            let (joined, cards) = resend().await;
            assert!(
                joined.contains("대기 중이거나 답하는 중") && cards == 0,
                "{joined}"
            );
            sqlx::query("DELETE FROM agy_acp_steering")
                .execute(&pool)
                .await
                .unwrap();
            let (kept, cards) = resend().await;
            assert!(kept.contains("준비되는 대로 한 번") && cards == 1, "{kept}");
            let (again, cards) = resend().await;
            assert!(
                again.contains("대기 중이거나 답하는 중") && cards == 1,
                "{again}"
            );
            sqlx::query(
                "WITH sent AS (UPDATE discord_chat_cards SET delivery_state = 'confirmed'
                               RETURNING pending_origin)
                 INSERT INTO imsg_reply_obligations
                     (origin_id, agent_id, channel_id, person_id, request_hash, expires_at,
                      admission, admission_kind, admitted_turn_id)
                 SELECT pending_origin, 'commands', $1, 42, 'x', now() + interval '1 day',
                        'admitted', 'queued', 'discord:' || $1 || ':555' FROM sent",
            )
            .bind(COMMAND_CHANNEL.to_string())
            .execute(&pool)
            .await
            .unwrap();
            steer("555").await;
            let (answering, cards) = resend().await;
            assert!(
                answering.contains("대기 중이거나 답하는 중") && cards == 1,
                "{answering}"
            );
            let clear = async |table: &'static str| {
                let delete = sqlx::AssertSqlSafe(format!("DELETE FROM {table}"));
                sqlx::query(delete).execute(&pool).await.unwrap();
            };
            clear("agy_acp_steering").await;
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            let (fresh, cards) = resend().await;
            assert!(
                fresh.contains("준비되는 대로 한 번") && cards == 2,
                "{fresh}"
            );
            clear("discord_chat_cards").await;
            sqlx::query(
                "INSERT INTO intake_outbox (target_instance_id, forwarded_by_instance_id, channel_id,
                     user_msg_id, request_owner_id, user_text, turn_kind, agent_id, provider, status,
                     dispatched_at, replay_source_message_ids)
                 VALUES ('desk-B', 'desk-A', $1, '1', '42', 'x', 'normal', 'commands', 'claude',
                         'dispatched', now(), ARRAY['1', '940487400000904'])",
            )
            .bind(COMMAND_CHANNEL.to_string())
            .execute(&pool)
            .await
            .unwrap();
            let (moving, cards) = resend().await;
            assert!(
                moving.contains("대기 중이거나 답하는 중") && cards == 0,
                "{moving}"
            );
        })
        .await;
        server.abort();
        lease.unlock().await.unwrap();
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn command_bot_answers_once_even_when_the_owner_cannot_receive_pg() {
    isolated(async {
        use crate::services::chat::{
            adk_session::build_namespaced_session_key, host_key_derivation::test_support::seed_row,
        };
        use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let data = command_data(pool.clone());
        data.shared.settings.write().await.owner_user_id = Some(42);
        crate::db::channel_home_preferences::write(
            &pool,
            &OwnerIdentity::new("claude", &COMMAND_CHANNEL.to_string()),
            0,
            uuid::Uuid::new_v4(),
            Some("test-node"),
        )
        .await
        .unwrap();
        let representative = command_data(pool.clone());
        representative.shared.settings.write().await.owner_user_id = Some(42);
        let answer_on = async |node: &'static str, name: &str| {
            let client = if node == "desk-A" {
                &representative
            } else {
                &data
            };
            let rig = command_rig(node, false).await;
            match name {
                "resume" => rig.invoke(client, name, Some(("cwd", ""))).await,
                "skill" => {
                    rig.invoke_inner(client, name, Some(("skill", "review")), false)
                        .await
                }
                _ => rig.invoke(client, name, None).await,
            }
        };
        for (both, gateway) in [(true, "desk-A"), (false, "test-node")] {
            register_workers(&pool, "test-node", both).await;
            let lease = hold_message_gateway(&data, gateway).await;
            let owner = if both {
                use crate::services::chat::{
                    host_teardown_gate::test_support::nameless_turn, mailbox_enqueue_intervention,
                };
                let channel = ChannelId::new(COMMAND_CHANNEL);
                session(&data, COMMAND_CHANNEL, "/work/owner").await;
                nameless_turn(&data.shared, channel).await;
                let item = status::test_support::queued_for_process(COMMAND_CHANNEL + 2);
                assert!(
                    mailbox_enqueue_intervention(&data.shared, &data.provider, channel, item)
                        .await
                        .enqueued
                );
                "test-node"
            } else {
                let hash = &representative.shared.token_hash;
                let key = build_namespaced_session_key(hash, &data.provider, "claude-example-cc");
                seed_row(&pool, "claude", Some(hash), &key, COMMAND_CHANNEL, None).await;
                "desk-A"
            };
            let card = async |node: &'static str, name: &str| {
                let answer = answer_on(node, name).await;
                assert_eq!(
                    answer["replies"].as_array().unwrap().len(),
                    1,
                    "{name} on {node}"
                );
                let messages = answer["messages"].as_array().unwrap();
                assert_eq!(messages.len(), 1, "{name}");
                messages[0].to_string()
            };
            let status = card(owner, "status").await;
            assert!(status.contains("채널 상태"), "{status}");
            assert!(card("desk-A", "help").await.contains("명령 안내"));
            let silent = json!({"replies": [], "messages": []});
            if both {
                assert!(
                    status.contains("작업 진행 중 · ")
                        && status.contains("초**")
                        && status.contains("대기 중인 글 1개"),
                    "{status}"
                );
                assert_eq!(answer_on("desk-A", "status").await, silent);
                assert_eq!(answer_on("test-node", "help").await, silent);
                let resume = answer_on("test-node", "resume").await;
                assert_eq!(
                    resume["replies"][0]["data"]["choices"][0]["value"],
                    "/work/owner"
                );
                assert_eq!(answer_on("desk-A", "resume").await, silent);
            } else {
                assert!(status.contains("대기 중인 글 확인 불가"), "{status}");
                for name in ["cancel-queued", "skill"] {
                    let answer = answer_on("desk-A", name).await;
                    assert_eq!(answer["replies"][0]["type"], 4);
                    let reason = answer["replies"][0]["data"]["content"].as_str().unwrap();
                    assert!(
                        reason.contains("실행 컴퓨터") && reason.contains("다시"),
                        "{reason}"
                    );
                    assert_eq!(answer["messages"], json!([]));
                }
            }
            lease.unlock().await.unwrap();
        }
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn command_bot_only_selected_node_toggles_without_session_pg() {
    isolated(async {
        use crate::services::chat::runtime_store::usage_footer;
        use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let channel = COMMAND_CHANNEL;
        let mut cfg = crate::config::Config::default();
        cfg.cluster.instance_id = Some("desk-B".into());
        register_intake_worker_provider("claude");
        register_boot_for_tests(&pool, &cfg, crate::config::ClusterRole::Runner)
            .await
            .unwrap();
        crate::db::channel_home_preferences::write(
            &pool,
            &OwnerIdentity::new("claude", &channel.to_string()),
            0,
            uuid::Uuid::new_v4(),
            Some("desk-B"),
        )
        .await
        .unwrap();
        let data = command_data(pool.clone());
        let _bot = command_rig("desk-B", false).await.ready(&data).await;
        for (node, reject_ack, owner, expected, thread) in [
            ("desk-A", false, 42, Value::Null, false),
            ("desk-A", false, 7, Value::Null, false),
            ("desk-B", false, 7, json!(4), false),
            ("desk-B", true, 42, json!(5), false),
            ("desk-B", false, 42, json!(5), true),
            ("desk-B", false, 42, json!(5), false),
        ] {
            data.shared.settings.write().await.owner_user_id = Some(owner);
            let mut rig = command_rig(node, reject_ack).await;
            if thread {
                rig.payload["type"] = json!(11);
                rig.payload["parent_id"] = json!(channel.to_string());
            }
            let response = rig.invoke(&data, "usage-footer", None).await;
            assert_eq!(response["replies"][0]["type"], expected);
            let executed = node == "desk-B" && !reject_ack && owner == 42;
            let messages = response["messages"].as_array().unwrap();
            assert_eq!(messages.len(), usize::from(executed));
            let target = channel + u64::from(thread);
            assert_eq!(usage_footer::enabled(Some(&pool), target).await, !executed);
        }
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn only_dashboard_people_read_found_conversations_privately_pg() {
    isolated(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            "INSERT INTO agents (id, name) VALUES ('ada', 'Ada');
             INSERT INTO session_transcripts (turn_id, agent_id, user_message, assistant_message)
             VALUES ('discord:41:77', 'ada', '부탁해', '내일 예약했어요')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut data = data(ProviderKind::Claude);
        data.shared =
            crate::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        {
            let mut settings = data.shared.settings.write().await;
            settings.owner_user_id = Some(7);
            settings.allowed_user_ids.push(42);
        }
        for shown in [false, true] {
            if shown {
                sqlx::query(
                    "INSERT INTO dashboard_users (id, name, color, role, discord_user_id)
                     VALUES ('u_member', 'fixture', '#404040', 'member', '42')",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            let rig = Rig::new().await;
            let result = rig
                .invoke_inner(&data, "find", Some(("word", "예약")), false)
                .await;
            assert_eq!(result["replies"][0]["data"]["flags"], 64);
            let [reply] = result["messages"].as_array().unwrap().as_slice() else {
                panic!("one private answer: {result}");
            };
            assert!(request_uri_is_webhook(&rig.writes.lock().unwrap()[0]));
            assert_eq!(reply["flags"], 68);
            let text = reply["content"].as_str().unwrap();
            assert_eq!(text.contains("**예약**했어요"), shown, "{text}");
            assert_eq!(
                text.contains(&format!(
                    "https://discord.com/channels/{COMMAND_GUILD}/41/77"
                )),
                shown,
                "{text}"
            );
        }
        pool.close().await;
        db.drop().await;
    });
}

enum Input {
    Channel,
    Thread,
    OChannel { home: &'static str },
    Observed,
}

fn o_channel_as_seen_by(
    node: &str,
    home: &str,
) -> crate::services::tui_o::cutover::test_override::ChannelsGuard {
    use crate::services::tui_o::{channel_policy::BootChannels, cutover};
    let config = serde_json::from_value(json!({
        "server": {},
        "cluster": {
            "enabled": true, "instance_id": node, "gateway_preferred_instance_id": "desk-A"
        },
        "agents": [{"id": "commands", "name": "commands", "channels": {
            "claude": {"id": COMMAND_CHANNEL.to_string(), "runtime": "tui", "o_home": home}
        }}],
        "tui_o": {"writer": {"all_tui": true}}
    }))
    .unwrap();
    cutover::test_override::force_boot(BootChannels::validate(&config).unwrap())
}

#[test]
fn command_bot_follows_the_node_that_takes_the_channel_text_pg() {
    isolated(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        register_desks(&pool).await;
        let data = command_data(pool.clone());
        data.shared.settings.write().await.owner_user_id = Some(42);
        let (ran, failed) = (json!(5), json!(4));
        let on_a = [ran.clone(), Value::Null];
        let on_b = [Value::Null, ran];
        let (mut seen, mut expected) = (Vec::new(), Vec::new());
        for (case, change, input, gateway, replies) in [
            (
                "the agent's default node",
                "INSERT INTO agents(id,name,provider,discord_channel_id,default_execution_node_id)
                 VALUES('commands','commands','claude','940487400011417','desk-B')",
                Input::Channel,
                None,
                on_b.clone(),
            ),
            (
                "a thread under that agent",
                "SELECT 1",
                Input::Thread,
                None,
                on_b.clone(),
            ),
            (
                "the default node is offline",
                "UPDATE worker_nodes SET status='offline' WHERE instance_id='desk-B'",
                Input::Channel,
                None,
                on_a.clone(),
            ),
            (
                "a live session on A while /node says B",
                "UPDATE worker_nodes SET status='online' WHERE instance_id='desk-B';
                 INSERT INTO channel_home_preferences
                    (provider,raw_channel_id,mode,home_instance_id,revision,operation_id)
                 VALUES('claude','940487400011417','override','desk-B',1,gen_random_uuid());
                 INSERT INTO sessions(session_key,provider,status,channel_id,instance_id)
                 VALUES('first','claude','idle','940487400011417','desk-A')",
                Input::Channel,
                None,
                on_a.clone(),
            ),
            (
                "a forwarded turn on B while /node says A",
                "UPDATE channel_home_preferences SET home_instance_id='desk-A';
                 UPDATE sessions SET instance_id='desk-B';
                 INSERT INTO intake_outbox(target_instance_id,forwarded_by_instance_id,channel_id,
                    user_msg_id,request_owner_id,user_text,turn_kind,agent_id,provider,status)
                 VALUES('desk-B','desk-A','940487400011417','1','42','text','foreground',
                    'commands','claude','spawned')",
                Input::Channel,
                None,
                on_b.clone(),
            ),
            (
                "live sessions on both nodes",
                "INSERT INTO sessions(session_key,provider,status,channel_id,instance_id)
                 VALUES('second','claude','idle','940487400011417','desk-A')",
                Input::Channel,
                None,
                [failed, Value::Null],
            ),
            (
                "only a session left by a removed node",
                "UPDATE sessions SET instance_id='desk-removed';
                 UPDATE agents SET default_execution_node_id=NULL;
                 UPDATE channel_home_preferences SET mode='inherit',home_instance_id=NULL",
                Input::Channel,
                None,
                on_a.clone(),
            ),
            (
                "nothing chosen while B takes the text",
                "SELECT 1",
                Input::Channel,
                Some("desk-B"),
                on_b.clone(),
            ),
            (
                "the default node is gone while B takes the text",
                "UPDATE agents SET default_execution_node_id='desk-C'",
                Input::Channel,
                Some("desk-B"),
                on_a.clone(),
            ),
            (
                "both nodes match the preferred label while A takes the text",
                "UPDATE agents SET default_execution_node_id=NULL,
                    preferred_intake_node_labels='[\"desk\"]';
                 UPDATE worker_nodes SET labels='[\"desk\"]',
                    capabilities=capabilities-'execution_readiness_version'",
                Input::Channel,
                Some("desk-A"),
                on_b.clone(),
            ),
            (
                "no node matches the preferred label while B takes the text",
                "UPDATE agents SET preferred_intake_node_labels='[\"gpu\"]'",
                Input::Channel,
                Some("desk-B"),
                on_b.clone(),
            ),
            (
                "an O channel whose configured home is B",
                "SELECT 1",
                Input::OChannel { home: "desk-B" },
                None,
                on_b.clone(),
            ),
            (
                "an O channel at home on A while /node says B",
                "UPDATE channel_home_preferences SET mode='override',home_instance_id='desk-B'",
                Input::OChannel { home: "desk-A" },
                None,
                on_b.clone(),
            ),
            (
                "routing that only observes while no node takes the text",
                "UPDATE channel_home_preferences SET home_instance_id='desk-A'",
                Input::Observed,
                None,
                on_a,
            ),
            (
                "routing that only observes while /node says A and B takes the text",
                "SELECT 1",
                Input::Observed,
                Some("desk-B"),
                on_b,
            ),
        ] {
            sqlx::raw_sql(change).execute(&pool).await.unwrap();
            let _mode = matches!(input, Input::Observed).then(|| {
                crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                    "ADK_INTAKE_ROUTING_MODE",
                    "observe".as_ref(),
                )
            });
            let lease = match gateway {
                Some(node) => Some(hold_message_gateway(&data, node).await),
                None => None,
            };
            for (node, reply) in ["desk-A", "desk-B"].into_iter().zip(replies) {
                let _hosts = (node == "desk-A"
                    && matches!(input, Input::OChannel { home: "desk-B" }))
                .then(|| {
                    crate::config::session_hosts::force_for_test(
                        Some(node),
                        &[(COMMAND_CHANNEL, node)],
                    )
                });
                let _view = match input {
                    Input::OChannel { home } => Some(o_channel_as_seen_by(node, home)),
                    _ => None,
                };
                let mut rig = command_rig(node, false).await;
                if matches!(input, Input::Thread) {
                    rig.payload["type"] = json!(11);
                    rig.payload["parent_id"] = json!(COMMAND_CHANNEL.to_string());
                }
                let response = rig.invoke(&data, "usage-footer", None).await;
                seen.push((case, node, response["replies"][0]["type"].clone()));
                expected.push((case, node, reply));
            }
            if let Some(lease) = lease {
                lease.unlock().await.unwrap();
            }
        }
        assert_eq!(seen, expected);
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn command_bot_uses_active_thread_owner_instead_of_parent_home_pg() {
    isolated(async {
        use crate::services::chat::runtime_store::usage_footer;
        use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        register_desks(&pool).await;
        let data = command_data(pool.clone());
        let parent = COMMAND_CHANNEL;
        let child = parent + 1;
        crate::db::channel_home_preferences::write(
            &pool,
            &OwnerIdentity::new("claude", &parent.to_string()),
            0,
            uuid::Uuid::new_v4(),
            Some("desk-A"),
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
          VALUES ('claude',$1,'desk-A',0,'active'),('claude',$2,'desk-A',0,'superseded'),
                 ('claude',$2,'desk-B',1,'active'),('codex',$2,'desk-A',0,'active')")
            .bind(parent.to_string())
            .bind(child.to_string())
            .execute(&pool).await.unwrap();
        let lease = hold_message_gateway(&data, "desk-A").await;
        for (node, allowed, offline, ack) in [
            ("desk-A", true, false, Value::Null),
            ("desk-B", false, false, json!(4)),
            ("desk-B", true, false, json!(5)),
            ("desk-A", true, true, json!(4)),
            ("desk-B", true, true, Value::Null),
        ] {
            if offline {
                sqlx::query("UPDATE worker_nodes SET status='offline' WHERE instance_id='desk-B'")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            data.shared.settings.write().await.owner_user_id = Some(if allowed { 42 } else { 7 });
            let mut rig = command_rig(node, false).await;
            rig.payload["type"] = json!(11);
            rig.payload["parent_id"] = json!(parent.to_string());
            let response = rig.invoke(&data, "usage-footer", None).await;
            assert_eq!(response["replies"][0]["type"], ack, "{node} {offline}");
            if offline && node == "desk-A" {
                assert_eq!(response["replies"][0]["data"]["content"], UNAVAILABLE);
            }
            assert_eq!(
                response["messages"].as_array().unwrap().len(),
                usize::from(ack == json!(5))
            );
            assert!(usage_footer::enabled(Some(&pool), parent).await);
        }
        assert!(!usage_footer::enabled(Some(&pool), child).await);
        lease.unlock().await.unwrap();
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn command_bot_owner_wins_over_each_nodes_own_host_config_pg() {
    isolated(async {
        use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        register_desks(&pool).await;
        let data = command_data(pool.clone());
        data.shared.settings.write().await.owner_user_id = Some(42);
        sqlx::raw_sql(
            "INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
             VALUES('claude','940487400011417','desk-B',0,'active');
             INSERT INTO sessions(session_key,provider,status,channel_id,instance_id)
             VALUES('live','claude','idle','940487400011417','desk-B')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let lease = hold_message_gateway(&data, "desk-A").await;
        let _parent_unresolved = force_relation_for_test(COMMAND_CHANNEL, Relation::Unresolved);
        for (node, host, reply) in [
            ("desk-A", Some("desk-A"), Value::Null),
            ("desk-A", None, Value::Null),
            ("desk-B", Some("desk-A"), json!(5)),
            ("desk-B", Some("desk-B"), json!(5)),
        ] {
            let hosts = host.map(|host| (COMMAND_CHANNEL, host));
            let _hosts = crate::config::session_hosts::force_for_test(Some(node), hosts.as_slice());
            let rig = command_rig(node, false).await;
            let response = rig.invoke(&data, "usage-footer", None).await;
            assert_eq!(response["replies"][0]["type"], reply, "{node} {host:?}");
        }
        lease.unlock().await.unwrap();
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn command_bot_allowall_runs_on_the_node_that_takes_the_text_pg() {
    isolated(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        register_desks(&pool).await;
        sqlx::raw_sql(
            "INSERT INTO sessions(session_key,provider,status,channel_id,instance_id)
             VALUES('first','claude','idle','940487400011417','desk-A')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let data = command_data(pool.clone());
        let mut lease = Some(hold_message_gateway(&data, "desk-B").await);
        let status = Some(("action", "status"));
        for (owner, a, b) in [
            (Some(42), Value::Null, json!(5)),
            (Some(7), Value::Null, json!(4)),
            (None, json!(4), Value::Null),
        ] {
            if owner.is_none() {
                lease.take().unwrap().unlock().await.unwrap();
            }
            data.shared.settings.write().await.owner_user_id = owner.or(Some(42));
            for (node, expected) in [("desk-A", a), ("desk-B", b)] {
                let rig = command_rig(node, false).await;
                let response = rig.invoke_inner(&data, "allowall", status, false).await;
                assert_eq!(response["replies"][0]["type"], expected, "{owner:?} {node}");
                let shown = response["messages"].to_string().contains("공개 접근이");
                assert_eq!(shown, expected == 5, "{owner:?} {node}");
            }
        }
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn command_bot_standby_answers_under_a_parent_bound_by_name_pg() {
    isolated(async {
        use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        register_desks(&pool).await;
        let parent = COMMAND_CHANNEL.to_string();
        crate::db::channel_home_preferences::write(
            &pool,
            &OwnerIdentity::new("claude", &parent),
            0,
            uuid::Uuid::new_v4(),
            Some("desk-B"),
        )
        .await
        .unwrap();
        let data = command_data(pool.clone());
        data.shared.settings.write().await.owner_user_id = Some(42);
        for binding in [
            json!({"name": "example-cc"}),
            json!({"aliases": ["example-cc"]}),
        ] {
            bind_command_channel(binding.clone());
            for (node, expected) in [("desk-B", json!(5)), ("desk-A", Value::Null)] {
                let mut rig = command_rig(node, false).await;
                rig.payload["type"] = json!(11);
                rig.payload["name"] = json!("child");
                rig.payload["parent_id"] = json!(parent);
                rig.ready(&data).await;
                let response = rig.invoke(&data, "usage-footer", None).await;
                assert_eq!(
                    response["replies"][0]["type"], expected,
                    "{binding} on {node}"
                );
            }
        }
        pool.close().await;
        db.drop().await;
    });
}

fn command_runtime_with_registry(
    pool: sqlx::PgPool,
    registry: &Arc<status::HealthRegistry>,
    provider: ProviderKind,
) -> Arc<SharedData> {
    let mut shared = crate::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = provider.clone();
    data.settings.get_mut().provider = provider;
    data.health_registry = Arc::downgrade(registry);
    data.http.cached_bot_token.set("test-token".into()).unwrap();
    shared
}

async fn receiver_with_codex(pool: &sqlx::PgPool) -> (Data, Arc<status::HealthRegistry>) {
    crate::db::agents::insert_agent_channels_for_tests(
        pool,
        "commands",
        Some(&COMMAND_CHANNEL.to_string()),
        None,
    )
    .await;
    let registry = Arc::new(crate::new_registry());
    let mut receiver = command_data(pool.clone());
    let mut config = (*crate::config_live_reload::current().unwrap()).clone();
    config.discord.channel_ai_switch = vec!["commands".into()];
    crate::config_live_reload::install(config);
    Arc::get_mut(&mut receiver.shared).unwrap().health_registry = Arc::downgrade(&registry);
    let codex = command_runtime_with_registry(pool.clone(), &registry, ProviderKind::Codex);
    registry.register_standby("codex".into(), codex).await;
    (receiver, registry)
}

async fn change_command_default(pool: &sqlx::PgPool, switching: bool) {
    use crate::db::agents::channel_ai;
    use crate::domain::provider::ProviderKind::Claude;
    use crate::services::settings::startup::sync_agents_from_config_pg;
    let id = COMMAND_CHANNEL;
    bind_command_channel(json!({"id": id.to_string()}));
    let mut config = (*crate::config_live_reload::current().unwrap()).clone();
    config.agents[0].provider = "claude".into();
    sync_agents_from_config_pg(pool, &config.agents)
        .await
        .unwrap();
    for channel in [id, id + 1] {
        channel_ai(pool, channel, id, &Claude, None).await.unwrap();
    }
    config.agents = serde_json::from_value(json!([{
        "id":"commands", "name":"commands", "provider":"codex",
        "channels":{"codex":{"id":id.to_string()}}
    }]))
    .unwrap();
    config.discord.channel_ai_switch = switching
        .then(|| "commands".to_owned())
        .into_iter()
        .collect();
    config.discord.bots = serde_json::from_value(json!({
        "provider":{"provider":"codex"}, "provider_2":{"provider":"claude"}
    }))
    .unwrap();
    crate::config_live_reload::install(config.clone());
    sync_agents_from_config_pg(pool, &config.agents)
        .await
        .unwrap();
}

async fn post_switch_input(shared: &Arc<SharedData>, channel: ChannelId, message: u64) {
    use crate::services::chat::mailbox_enqueue_intervention;
    use crate::services::turn_orchestrator::{
        pending_queue_item_to_intervention, test_support::queue_item,
    };
    let raw = pending_queue_item_to_intervention(
        queue_item(channel.get(), message, 7, 1, "follow up"),
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    );
    let result = mailbox_enqueue_intervention(shared, &shared.provider, channel, raw).await;
    assert!(
        result.enqueued && result.persistence_error.is_none(),
        "input {message} on {}: {:?}",
        shared.provider.as_str(),
        result.persistence_error
    );
}

async fn save_command_provider(pool: &sqlx::PgPool, provider: &ProviderKind) {
    use crate::db::agents::{DefinitionWrite, begin_definition_edit_pg};
    use crate::services::chat::agentdesk_config::AgentDefinitionEdit;
    use crate::services::settings::startup::upsert_agent_from_config_pg;
    let mut tx = begin_definition_edit_pg(pool).await.unwrap();
    let mut edit = AgentDefinitionEdit::existing("commands").unwrap().unwrap();
    edit.rebind(Some(provider.as_str()), [None; 4]).unwrap();
    assert!(
        upsert_agent_from_config_pg(&mut tx, edit.agent(), DefinitionWrite::SetProvider)
            .await
            .unwrap()
    );
    edit.save().unwrap();
    tx.commit().await.unwrap();
    let channel = ChannelId::new(COMMAND_CHANNEL);
    for bot in [ProviderKind::Claude, ProviderKind::Codex] {
        assert_eq!(
            crate::services::chat::settings::receives(channel, None, &bot),
            &bot == provider,
            "receiver at commit for {provider:?}"
        );
    }
}

#[test]
fn default_ai_reload_delivers_waiting_and_first_input_once_pg() {
    const CASE: &str = "ADK_TEST_DEFAULT_AI_RELOAD";
    let Ok(case) = std::env::var(CASE) else {
        let name = concat!(
            module_path!(),
            "::default_ai_reload_delivers_waiting_and_first_input_once_pg"
        );
        let mut failed = Vec::new();
        for scenario in ["empty", "waiting", "restart", "late", "rollback"] {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.split_once("::").unwrap().1, "--nocapture"])
                .env(CASE, scenario)
                .output()
                .unwrap();
            if !child.status.success()
                || !String::from_utf8_lossy(&child.stdout).contains("1 passed")
            {
                failed.push((scenario, child));
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
        return;
    };
    isolated(async {
        use crate::config_live_reload::{self as live, ReloadOutcome};
        use crate::db::agents::{channel_ai, channel_selection};
        use crate::domain::provider::ProviderKind::{Claude, Codex};
        use crate::services::chat::queue::{
            cancel_backstop_test_support::set_owner_wake_for_tests, input_owner::ingress,
            waiting_inputs::list_waiting_inputs,
        };
        use crate::services::chat::recovery::boot::owner_cleanup::idle_inputs;
        use crate::services::tui_o::channel_policy as policy;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let id = COMMAND_CHANNEL;
        let channel = ChannelId::new(id);
        let path = crate::runtime_layout::config_file_path(&crate::config::runtime_root().unwrap());
        let mut config: crate::config::Config = serde_json::from_value(json!({
            "server": {},
            "cluster":{"enabled":true,"instance_id":"node","gateway_preferred_instance_id":"node"},
            "discord":{"channel_ai_switch":["commands"]},
            "agents":[{"id":"commands","name":"Commands","provider":"claude",
                "channels":{"claude":{"id":id.to_string(),"runtime":"tui","model":"original",
                    "reasoning_effort":"high","e2e_cell":true}}}],
            "tui_o":{"writer":{"all_tui":true}}
        }))
        .unwrap();
        let queued = !matches!(case.as_str(), "empty" | "late");
        if queued {
            for p in ["claude", "codex"] {
                config.providers.entry(p.into()).or_default().tui_hosting = Some(false);
            }
        }
        crate::config::save_to_path(&path, &config).unwrap();
        crate::services::provider_hosting::install_provider_hosting_config(&config);
        policy::install(&config).unwrap();
        live::install(config.clone());
        crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
            .await
            .unwrap();
        channel_ai(&pool, id, id, &Claude, None).await.unwrap();
        channel_ai(&pool, id + 1, id, &Claude, None).await.unwrap();
        let registry = Arc::new(crate::new_registry());
        let old = command_runtime_with_registry(pool.clone(), &registry, Claude);
        let new = command_runtime_with_registry(pool.clone(), &registry, Codex);
        new.settings.write().await.owner_user_id = Some(7);
        let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
        let first = id + 10;
        if queued {
            post_switch_input(&old, channel, first).await;
        }
        save_command_provider(&pool, &Codex).await;
        assert_eq!(
            channel_selection(&pool, id).await.unwrap(),
            Some((Codex, Some(Claude)))
        );
        let old = if case == "restart" {
            drop(old);
            command_runtime_with_registry(pool.clone(), &registry, Claude)
        } else {
            old
        };
        registry.register("claude".into(), old.clone()).await;
        registry.register("codex".into(), new.clone()).await;
        let gate = crate::services::tui_o::ownership::gate("codex");
        gate.acquired();
        if case == "rollback" {
            let pending = live::current().unwrap();
            assert!(policy::reconcile_channels(&pending, |ids| idle_inputs(&registry, ids)).await);
            post_switch_input(&new, channel, first + 1).await;
            save_command_provider(&pool, &Claude).await;
            let cancelled = live::current().unwrap();
            assert!(
                policy::reconcile_channels(&cancelled, |ids| idle_inputs(&registry, ids)).await
            );
            assert_eq!(
                channel_selection(&pool, id).await.unwrap(),
                Some((Claude, Some(Codex)))
            );
            assert!(!old.ready_for_input(channel, true).await);
            old.settings.write().await.owner_user_id = Some(7);
            let returning = Data {
                shared: old.clone(),
                provider: Claude,
                token: "test-token".into(),
            };
            let source = returning
                .selected(channel, channel, false, Some(first + 2))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(source.provider, Codex);
            post_switch_input(&source.shared, channel, first + 2).await;
            let return_gate = crate::services::tui_o::ownership::gate("claude");
            return_gate.acquired();
            old.resume_switches(Some(id)).await;
            assert!(old.ready_for_input(channel, true).await);
            return_gate.lost();
            assert!(
                list_waiting_inputs(&new.mailbox(channel))
                    .await
                    .unwrap()
                    .is_empty()
            );
            let inputs = list_waiting_inputs(&old.mailbox(channel)).await.unwrap();
            assert_eq!(
                inputs
                    .iter()
                    .rev()
                    .map(|m| m.message_id)
                    .collect::<Vec<_>>(),
                [first, first + 1, first + 2]
            );
            save_command_provider(&pool, &Codex).await;
        }
        let config = live::current().unwrap();
        let applied = policy::reconcile_channels(&config, |ids| idle_inputs(&registry, ids)).await;
        let modes = (
            ingress::execution(&Claude, id),
            ingress::execution(&Codex, id),
        );
        let data = Data {
            shared: new.clone(),
            provider: Codex,
            token: "test-token".into(),
        };
        if case != "restart" && case != "rollback" {
            let message = if case == "late" { first } else { first + 1 };
            let selected = data
                .selected(channel, channel, false, Some(message))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(selected.provider, Claude);
            post_switch_input(&selected.shared, channel, message).await;
            selected.shared.transfer_waiting(channel).await.unwrap();
        }
        new.resume_switches(None).await;
        assert_eq!(
            channel_selection(&pool, id).await.unwrap(),
            Some((Codex, None)),
            "{case} applied={applied} modes={modes:?}"
        );
        assert!(new.ready_for_input(channel, true).await);
        if matches!(case.as_str(), "late" | "restart") {
            assert!(
                data.selected(channel, channel, false, Some(first + 1))
                    .await
                    .unwrap()
                    .is_none()
            );
            post_switch_input(&new, channel, first + 1).await;
        }
        let moved = list_waiting_inputs(&new.mailbox(channel)).await.unwrap();
        let mut expected = match case.as_str() {
            "empty" => vec![first + 1],
            "rollback" => vec![first, first + 1, first + 2],
            _ => vec![first, first + 1],
        };
        assert_eq!(
            moved.iter().rev().map(|m| m.message_id).collect::<Vec<_>>(),
            expected,
            "{case} applied={applied} modes={modes:?}"
        );
        assert!(
            list_waiting_inputs(&old.mailbox(channel))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            channel_ai(&pool, id + 1, id, &Codex, None).await.unwrap(),
            Claude
        );
        save_command_provider(&pool, &Claude).await;
        assert!(matches!(
            live::reload_from_path(&path, policy::writer_boot),
            ReloadOutcome::Applied { .. }
        ));
        let restored = live::current().unwrap();
        let binding = restored.agents[0].channels.get("claude").unwrap();
        assert_eq!(binding.e2e_cell, Some(true));
        assert!(binding.model.is_none() && binding.reasoning_effort.is_none());
        if queued {
            use crate::services::chat::queue::cancel_backstop_test_support::owner_wakes;
            use crate::services::provider_hosting::resolve_provider_session_selection_with_channel;
            old.settings.write().await.owner_user_id = Some(7);
            let returned = crate::services::tui_o::ownership::gate("claude");
            returned.acquired();
            old.resume_switches(Some(id)).await;
            assert_eq!(
                channel_selection(&pool, id).await.unwrap(),
                Some((Claude, None))
            );
            assert!(policy::reconcile_channels(&restored, |ids| idle_inputs(&registry, ids)).await);
            let screen = |kind| {
                resolve_provider_session_selection_with_channel(&kind, true, Some(id))
                    .requested_tui_hosting
            };
            assert!(screen(Claude) && !screen(Codex));
            let wakes = owner_wakes(channel);
            old.resume_switches(Some(id)).await;
            assert_eq!(owner_wakes(channel), wakes + 1);
            let next = expected.last().unwrap() + 1;
            post_switch_input(&old, channel, next).await;
            expected.push(next);
            let inputs = list_waiting_inputs(&old.mailbox(channel)).await.unwrap();
            assert_eq!(
                inputs
                    .iter()
                    .rev()
                    .map(|m| m.message_id)
                    .collect::<Vec<_>>(),
                expected,
                "{case}"
            );
            assert!(
                list_waiting_inputs(&new.mailbox(channel))
                    .await
                    .unwrap()
                    .is_empty()
            );
            returned.lost();
        }
        set_owner_wake_for_tests(channel, previous);
        gate.lost();
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn model_change_transfers_the_auto_selected_queue_back_to_the_receiver_pg() {
    isolated(async {
        use crate::db::agents::{self, AutoPlan, ChannelAssignment, ConversationRoute};
        use crate::domain::provider::ProviderKind::{Antigravity, Claude, Codex};
        use crate::services::chat::queue::{
            cancel_backstop_test_support::set_owner_wake_for_tests,
            waiting_inputs::list_waiting_inputs,
        };
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (receiver, registry) = receiver_with_codex(&pool).await;
        let _ = receiver
            .shared
            .http
            .cached_bot_token
            .set(receiver.token.clone());
        registry
            .register("claude".into(), receiver.shared.clone())
            .await;
        let agy = command_runtime_with_registry(pool.clone(), &registry, Antigravity);
        registry
            .register_standby("antigravity".into(), agy.clone())
            .await;
        let parent = ChannelId::new(COMMAND_CHANNEL);
        let thread = ChannelId::new(COMMAND_CHANNEL + 2);
        crate::services::channel_roles::config_projection::remember_thread_parent(thread, parent);
        let codex = receiver
            .shared
            .channel_runtime(parent, &Codex)
            .await
            .unwrap()
            .shared;
        let gate = crate::services::tui_o::ownership::gate("claude");
        gate.acquired();
        for (channel, assigned, next) in [(parent, Codex, &agy), (thread, Antigravity, &codex)] {
            let id = channel.get();
            let first = id + 10;
            let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
            agents::set_auto_channel_mode(&pool, id, parent.get(), true)
                .await
                .unwrap();
            let AutoPlan::Pick(pick) =
                agents::prepare_auto_channel(&pool, id, parent.get(), &Claude, Some(first))
                    .await
                    .unwrap()
            else {
                panic!("expected an unassigned conversation");
            };
            let choice = ChannelAssignment {
                provider: assigned.clone(),
                model: "selected".into(),
                effort: "medium".into(),
                reason: "auto".into(),
            };
            assert_eq!(
                pick.finish(&pool, choice.clone()).await.unwrap(),
                ConversationRoute::Assigned(choice)
            );
            assert!(receiver.complete_channel_switch(channel).await.unwrap());
            let selected = receiver
                .selected(channel, parent, false, Some(first))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(selected.provider, assigned);
            assert!(selected.shared.ready_for_input(channel, true).await);
            post_switch_input(&selected.shared, channel, first).await;
            for target in [next, &receiver.shared] {
                target.settings.write().await.owner_user_id = Some(7);
                receiver
                    .choose(channel, &target.provider, std::future::ready(Ok(())))
                    .await
                    .unwrap();
                assert!(target.ready_for_input(channel, true).await);
            }
            post_switch_input(&receiver.shared, channel, first + 1).await;
            for source in [&selected.shared, next] {
                assert!(
                    list_waiting_inputs(&source.mailbox(channel))
                        .await
                        .unwrap()
                        .is_empty()
                );
            }
            let moved = list_waiting_inputs(&receiver.shared.mailbox(channel))
                .await
                .unwrap();
            assert_eq!(
                moved.iter().rev().map(|m| m.message_id).collect::<Vec<_>>(),
                [first, first + 1]
            );
            set_owner_wake_for_tests(channel, previous);
        }
        gate.lost();
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn default_change_finishes_when_the_previous_bot_is_gone_pg() {
    isolated(async {
        use crate::db::agents::channel_selection;
        use crate::domain::provider::ProviderKind::{Claude, Codex};
        use crate::services::chat::queue::cancel_backstop_test_support::{
            owner_wakes, set_owner_wake_for_tests,
        };
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        change_command_default(&pool, true).await;
        let registry = Arc::new(crate::new_registry());
        let codex = command_runtime_with_registry(pool.clone(), &registry, Codex);
        registry.register("codex".into(), codex.clone()).await;
        let gate = crate::services::tui_o::ownership::gate("codex");
        gate.acquired();
        let channel = ChannelId::new(COMMAND_CHANNEL);
        let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
        let before = owner_wakes(channel);
        assert!(codex.transfer_waiting(channel).await.is_err());
        assert_eq!(
            channel_selection(&pool, COMMAND_CHANNEL).await.unwrap(),
            Some((Codex, Some(Claude)))
        );
        assert_eq!(owner_wakes(channel), before);
        let mut config = (*crate::config_live_reload::current().unwrap()).clone();
        config.discord.bots.remove("provider_2");
        crate::config_live_reload::install(config);
        assert!(codex.transfer_waiting(channel).await.unwrap());
        assert_eq!(
            channel_selection(&pool, COMMAND_CHANNEL).await.unwrap(),
            Some((Codex, None))
        );
        assert_eq!(owner_wakes(channel), before + 1);
        set_owner_wake_for_tests(channel, previous);
        gate.lost();
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn default_change_keeps_existing_thread_choice_only_when_switching_is_enabled_pg() {
    isolated(async {
        use crate::db::agents::channel_selection;
        use crate::domain::provider::ProviderKind::{Claude, Codex};
        for switching in [true, false] {
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            change_command_default(&pool, switching).await;
            let id = COMMAND_CHANNEL;
            assert_eq!(
                channel_selection(&pool, id).await.unwrap(),
                if switching {
                    Some((Codex, Some(Claude)))
                } else {
                    Some((Claude, None))
                }
            );
            assert_eq!(
                channel_selection(&pool, id + 1).await.unwrap(),
                Some((Claude, None))
            );
            let thread = crate::db::agents::channel_ai(&pool, id + 1, id, &Claude, None)
                .await
                .unwrap();
            assert_eq!(thread, if switching { Claude } else { Codex });
            assert_eq!(
                channel_selection(&pool, id + 1).await.unwrap(),
                Some((thread, None))
            );
            pool.close().await;
            db.drop().await;
        }
    });
}

#[test]
fn recorded_reply_switch_wakes_the_next_ai_without_blocking_ownership_pg() {
    isolated(async {
        use crate::db::agents::channel_selection;
        use crate::domain::ids::{MessageId, UserId};
        use crate::domain::provider::ProviderKind::{Claude, Codex};
        use crate::services::chat::{
            agy_delivery::recovery_ports::delivery_fixture::finish_switch_reply,
            increment_global_active, mailbox_try_start_turn,
            queue::waiting_inputs::list_waiting_inputs,
        };
        use crate::services::provider::CancelToken;
        use crate::services::turn_orchestrator::test_support::queue_item;
        use crate::test_support::wait::{WAIT_CAP, await_within};

        const CHILD: &str = "ADK_TEST_REPLY_SWITCH_DB";
        let Ok(url) = std::env::var(CHILD) else {
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            db.connect_and_migrate().await.close().await;
            let name = concat!(
                module_path!(),
                "::recorded_reply_switch_wakes_the_next_ai_without_blocking_ownership_pg"
            );
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", name.split_once("::").unwrap().1, "--nocapture"])
                .env(CHILD, &db.database_url)
                .kill_on_drop(true);
            let result = await_within(child.output(), WAIT_CAP).await.unwrap();
            db.drop().await;
            assert!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "{result:?}"
            );
            return;
        };
        let pool = crate::db::postgres::connect_test_pool(&url, "reply_switch")
            .await
            .unwrap();
        let (data, registry) = receiver_with_codex(&pool).await;
        let _ = data.shared.http.cached_bot_token.set(data.token.clone());
        registry
            .register("claude".into(), data.shared.clone())
            .await;
        let channel = ChannelId::new(COMMAND_CHANNEL);
        let gate = crate::services::tui_o::ownership::gate("claude");
        gate.acquired();
        let target = data.shared.channel_runtime(channel, &Codex).await.unwrap();
        target.shared.settings.write().await.owner_user_id = Some(7);
        let old = data.shared.mailbox(channel);
        old.v2_ensure_channel(&data.shared.queue_persistence_context(&Claude), channel)
            .await
            .unwrap();
        let cancel = Arc::new(CancelToken::new());
        let first = COMMAND_CHANNEL + 10;
        let waiting = first + 1;
        assert!(
            mailbox_try_start_turn(
                &data.shared,
                channel,
                cancel.clone(),
                UserId::new(7),
                MessageId::new(first)
            )
            .await
        );
        increment_global_active(&data.shared, "switch during recorded reply");
        data.choose(channel, &Codex, std::future::ready(Ok(())))
            .await
            .unwrap();
        assert_eq!(
            channel_selection(&pool, COMMAND_CHANNEL).await.unwrap(),
            Some((Codex, Some(Claude)))
        );
        old.v2_admit_ticket(
            queue_item(COMMAND_CHANNEL, waiting, 7, 1, "follow up"),
            "follow-up".into(),
        )
        .await
        .unwrap();
        assert_eq!(
            old.snapshot().await.active_user_message_id,
            Some(MessageId::new(first))
        );
        use crate::services::chat::queue::cancel_backstop_test_support::{
            owner_wakes, set_owner_wake_for_tests,
        };
        let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
        let wakes = owner_wakes(channel);
        finish_switch_reply(
            data.shared.clone(),
            gate.clone(),
            first,
            COMMAND_CHANNEL,
            cancel.turn_nonce().unwrap(),
        )
        .await;
        set_owner_wake_for_tests(channel, previous);
        assert_eq!(owner_wakes(channel), wakes + 1);
        assert!(old.snapshot().await.cancel_token.is_none());
        assert!(list_waiting_inputs(&old).await.unwrap().is_empty());
        assert_eq!(
            channel_selection(&pool, COMMAND_CHANNEL).await.unwrap(),
            Some((Codex, None))
        );
        let moved = list_waiting_inputs(&target.shared.mailbox(channel))
            .await
            .unwrap();
        assert_eq!(
            moved.iter().map(|m| m.message_id).collect::<Vec<_>>(),
            [waiting]
        );
        gate.lost();
        pool.close().await;
    });
}

#[test]
fn late_switch_wakes_transferred_messages_before_the_unmovable_head_pg() {
    isolated(async {
        use crate::db::agents::channel_selection;
        use crate::domain::provider::ProviderKind::{Claude, Codex};
        use crate::services::chat::queue::{
            cancel_backstop_test_support::{owner_wakes, set_owner_wake_for_tests},
            waiting_inputs::list_waiting_inputs,
        };
        use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
        use crate::services::turn_orchestrator::test_support::queue_item;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (data, registry) = receiver_with_codex(&pool).await;
        let _ = data.shared.http.cached_bot_token.set(data.token.clone());
        registry
            .register("claude".into(), data.shared.clone())
            .await;
        let channel = ChannelId::new(COMMAND_CHANNEL);
        let gate = crate::services::tui_o::ownership::gate("claude");
        gate.acquired();
        let target = data.shared.channel_runtime(channel, &Codex).await.unwrap();
        target.shared.settings.write().await.owner_user_id = Some(7);
        let old = data.shared.mailbox(channel);
        old.v2_ensure_channel(&data.shared.queue_persistence_context(&Claude), channel)
            .await
            .unwrap();
        let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
        data.choose(channel, &Codex, std::future::ready(Ok(())))
            .await
            .unwrap();
        assert_eq!(
            channel_selection(&pool, COMMAND_CHANNEL).await.unwrap(),
            Some((Codex, None))
        );
        let first = COMMAND_CHANNEL + 21;
        let api = SYNTHETIC_KEY_BASE + 2;
        for id in [first, first + 1] {
            old.v2_admit_ticket(
                queue_item(COMMAND_CHANNEL, id, 7, 1, "late"),
                id.to_string(),
            )
            .await
            .unwrap();
        }
        old.v2_admit_ticket_with_context(
            queue_item(COMMAND_CHANNEL, api, 7, 1, "api"),
            "api".into(),
            json!({"origin":"headless","source":"api","request_owner":7,"is_dm":false}),
        )
        .await
        .unwrap();
        let before = owner_wakes(channel);
        data.shared.transfer_waiting(channel).await.unwrap();
        let moved = list_waiting_inputs(&target.shared.mailbox(channel))
            .await
            .unwrap();
        assert_eq!(
            moved.iter().rev().map(|m| m.message_id).collect::<Vec<_>>(),
            [first, first + 1]
        );
        let left = list_waiting_inputs(&old).await.unwrap();
        assert_eq!(left.iter().map(|m| m.message_id).collect::<Vec<_>>(), [api]);
        assert_eq!(owner_wakes(channel), before + 1);
        data.shared.transfer_waiting(channel).await.unwrap();
        assert_eq!(owner_wakes(channel), before + 1);
        set_owner_wake_for_tests(channel, previous);
        gate.lost();
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn resume_returns_to_receiver_while_leaving_selected_ai_pg() {
    isolated(async {
        use crate::db::agents::{channel_selection, finish_switch};
        use crate::domain::provider::ProviderKind::{Claude, Codex};
        use crate::services::chat::queue::input_owner::drive::{
            claim_turn, grant_stalled_for_tests,
        };
        use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
        use crate::services::turn_orchestrator::{ChannelMailboxHandle, test_support::queue_item};

        async fn run_once(mailbox: ChannelMailboxHandle, id: u64) {
            let front = grant_stalled_for_tests(mailbox.clone(), COMMAND_CHANNEL)
                .await
                .unwrap();
            assert_eq!(front.1.message_id, id);
            let claim = claim_turn(&mailbox, id, &front).await.unwrap().unwrap();
            mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .unwrap()
                        .complete_claimed_locally((claim.front(), claim.number()), 0)
                        .map_err(|e| format!("{e:?}"))
                })
                .await
                .unwrap();
            assert!(
                grant_stalled_for_tests(mailbox, COMMAND_CHANNEL)
                    .await
                    .is_none()
            );
        }

        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (data, registry) = receiver_with_codex(&pool).await;
        let _ = data.shared.http.cached_bot_token.set(data.token.clone());
        registry
            .register("claude".into(), data.shared.clone())
            .await;
        let channel = ChannelId::new(COMMAND_CHANNEL);
        let old = data.shared.mailbox(channel);
        old.v2_ensure_channel(&data.shared.queue_persistence_context(&Claude), channel)
            .await
            .unwrap();
        let api = SYNTHETIC_KEY_BASE + 1;
        old.v2_admit_ticket_with_context(
            queue_item(COMMAND_CHANNEL, api, 7, 1, "queued"),
            "queued".into(),
            json!({"origin":"headless","source":"api","request_owner":7,"is_dm":false}),
        )
        .await
        .unwrap();
        let gate = crate::services::tui_o::ownership::gate("claude");
        gate.acquired();
        data.choose(channel, &Codex, std::future::ready(Ok(())))
            .await
            .unwrap();
        assert_eq!(
            channel_selection(&pool, channel.get()).await.unwrap(),
            Some((Codex, Some(Claude)))
        );
        let bindings = async || {
            crate::db::agents::load_agent_channel_bindings_pg(&pool, "commands")
                .await
                .unwrap()
                .unwrap()
        };
        let pending = bindings().await;
        assert_eq!(
            pending.provider_for_request(None, |_| true),
            Some(Claude),
            "unassigned server turn must stay on Claude until the queue drains"
        );
        assert_eq!(pending.resolved_primary_provider_kind(), Some(Claude));
        assert_eq!(
            pending.provider_for_request(Some(&Codex), |_| true),
            Some(Codex)
        );
        run_once(old, api).await;
        data.shared.transfer_waiting(channel).await.unwrap();
        gate.lost();
        assert_eq!(
            channel_selection(&pool, channel.get()).await.unwrap(),
            Some((Codex, None))
        );
        let settled = bindings().await;
        assert_eq!(settled.provider_for_request(None, |_| true), Some(Codex));
        assert_eq!(settled.resolved_primary_provider_kind(), Some(Codex));
        assert_eq!(
            settled.provider_for_request(Some(&Claude), |_| true),
            Some(Claude)
        );

        let message = COMMAND_CHANNEL + 1;
        let next = data
            .selected(channel, channel, false, Some(message))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.provider, Codex);
        let new = next.shared.mailbox(channel);
        new.v2_ensure_channel(&next.shared.queue_persistence_context(&Codex), channel)
            .await
            .unwrap();
        new.v2_admit_ticket(
            queue_item(COMMAND_CHANNEL, message, 7, 1, "next"),
            "next".into(),
        )
        .await
        .unwrap();
        run_once(new, message).await;

        let resume = async {
            data.shared
                .session_transition_locks
                .acquire(channel)
                .await
                .map(drop)
                .map_err(|_| "receiver transition busy".into())
        };
        data.choose(channel, &Claude, resume)
            .await
            .expect("resume on the receiver");
        assert_eq!(
            channel_selection(&pool, channel.get()).await.unwrap(),
            Some((Claude, Some(Codex)))
        );
        finish_switch(&pool, channel.get(), &Codex, &Claude)
            .await
            .unwrap();
        let _turn = data
            .shared
            .session_transition_locks
            .acquire(channel)
            .await
            .unwrap();
        data.choose(channel, &Claude, std::future::ready(Ok(())))
            .await
            .expect("same AI model save");
        assert_eq!(
            channel_selection(&pool, channel.get()).await.unwrap(),
            Some((Claude, None))
        );
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn data_choose_before_first_message_inherits_parent_pg() {
    isolated(async {
        use crate::commands::config::{
            ModelPickerAction, build_model_picker_components_from_snapshot, model_picker_auto_mode,
            parse_model_picker_custom_id,
        };
        use crate::db::agents::{channel_selection, finish_switch};
        use crate::domain::provider::ProviderKind::{Antigravity, Claude, Codex};
        use crate::services::channel_roles::config_projection::remember_thread_parent;
        use crate::services::chat::models::launch::effective_model_snapshot;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (data, _registry) = receiver_with_codex(&pool).await;
        let parent = ChannelId::new(COMMAND_CHANNEL);
        let child = ChannelId::new(COMMAND_CHANNEL + 131);
        let prepare = || std::future::ready(Ok(()));
        let enabled = crate::config_live_reload::current().unwrap();
        let mut off = (*enabled).clone();
        off.discord = Default::default();
        crate::config_live_reload::install(off);
        let rows = build_model_picker_components_from_snapshot(
            effective_model_snapshot(&data.shared, parent).await,
            parent,
            Claude,
            None,
            data.can_switch_ai(parent).await.unwrap(),
            model_picker_auto_mode(data.shared.pg_pool.as_ref(), parent).await,
        )
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        let menu = &json!(rows)[0]["components"][0]["custom_id"];
        assert_eq!(
            parse_model_picker_custom_id(menu.as_str().unwrap(), parent),
            Some((ModelPickerAction::Select(Some(Claude)), parent))
        );
        assert!(data.choose(parent, &Codex, prepare()).await.is_err());
        assert_eq!(
            channel_selection(&pool, parent.get()).await.unwrap(),
            Some((Claude, None))
        );
        crate::config_live_reload::install((*enabled).clone());
        assert!(data.can_switch_ai(parent).await.unwrap());
        assert!(!data.can_switch_ai(child).await.unwrap());
        data.choose(parent, &Codex, prepare())
            .await
            .expect("first channel choice");
        assert_eq!(
            channel_selection(&pool, parent.get()).await.unwrap(),
            Some((Codex, Some(Claude)))
        );
        finish_switch(&pool, parent.get(), &Claude, &Codex)
            .await
            .unwrap();
        remember_thread_parent(child, parent);
        assert!(data.can_switch_ai(child).await.unwrap());
        data.choose(child, &Antigravity, prepare())
            .await
            .expect("first thread choice");
        assert_eq!(
            channel_selection(&pool, child.get()).await.unwrap(),
            Some((Antigravity, Some(Codex)))
        );
        assert_eq!(
            channel_selection(&pool, parent.get()).await.unwrap(),
            Some((Codex, None))
        );
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn split_gateway_receiver_completes_remote_provider_switch_pg() {
    isolated(async {
        use crate::connect as boot;
        use crate::db::agents::{channel_ai, channel_selection, finish_switch};
        use crate::domain::provider::ProviderKind::{Claude, Codex};
        use crate::services::chat;
        use chat::queue::cancel_backstop_test_support::KickoffCompletion;
        const WORKER: &str = "ADK_TEST_SPLIT_SWITCH_DB";
        let id = COMMAND_CHANNEL + 132;
        let channel = ChannelId::new(id);
        let registry = Arc::new(crate::new_registry());
        bind_command_channel(json!({"id": COMMAND_CHANNEL.to_string(), "tui_hosting":false}));
        let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
        let cap = Duration::from_secs(2);
        if let Ok(url) = std::env::var(WORKER) {
            let pool = crate::db::postgres::connect_test_pool(&url, "standby")
                .await
                .unwrap();
            let worker = command_runtime_with_registry(pool.clone(), &registry, Codex);
            chat::recovery::boot::register_standby_and_settle_reconcile(
                &registry,
                &Codex,
                &worker,
                || {
                    boot::spawns::run_bot_spawn_execution_runtime_tasks(&worker, &Codex);
                },
            )
            .await;
            channel_ai(&pool, id, COMMAND_CHANNEL, &Codex, Some(&Claude))
                .await
                .unwrap();
            chat::turn_completion_events::publish_queue_eligible_completion_event(
                &worker,
                channel,
                Some(47),
            );
            crate::test_support::wait::poll_within(
                async || {
                    (channel_selection(&pool, id).await.unwrap() == Some((Claude, None)))
                        .then_some(())
                        .ok_or_else(|| "remote switch still pending".into())
                },
                cap,
                "standby completion",
            )
            .await
            .unwrap();
            return;
        }
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let gateway = command_runtime_with_registry(pool.clone(), &registry, Claude);
        registry.register("claude".into(), gateway.clone()).await;
        registry
            .register_standby(
                "codex".into(),
                command_runtime_with_registry(pool.clone(), &registry, Codex),
            )
            .await;
        let gate = crate::services::tui_o::ownership::gate("claude");
        gate.acquired();
        channel_ai(&pool, id, COMMAND_CHANNEL, &Claude, Some(&Codex))
            .await
            .unwrap();
        finish_switch(&pool, id, &Claude, &Codex).await.unwrap();
        let _listening = chat::pg_wakeup::listening_for_tests(&pool).await;
        let done = KickoffCompletion::install(channel);
        gateway.mailbox(channel);
        chat::queue::spawn_turn_completion_idle_queue_listener(gateway, Claude);
        done.listener_ready(cap).await;
        let name = concat!(
            module_path!(),
            "::split_gateway_receiver_completes_remote_provider_switch_pg"
        );
        let child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name.split_once("::").unwrap().1, "--nocapture"])
            .env(WORKER, &db.database_url)
            .output()
            .await
            .unwrap();
        gate.lost();
        let selected = channel_selection(&pool, id).await.unwrap();
        pool.close().await;
        db.drop().await;
        assert!(
            child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        assert_eq!(selected, Some((Claude, None)));
    });
}

#[test]
fn auto_cross_provider_first_input_leaves_screen_pg() {
    use crate::config::session_hosts::screen_test_support::Screen;
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::chat::queue::waiting_inputs::list_waiting_inputs;
    use crate::services::chat::runtime_store::channel_prefs::{
        change_surface, restore_direct_mode,
    };
    use crate::services::session_host::surface_policy::mode;
    use crate::services::session_host::terminal_choice::Mode;
    use crate::services::tui_o::cutover::{intake_route, test_override, with_boot_channels};
    use crate::services::turn_orchestrator::test_support::queue_item;
    use ProviderKind::{Antigravity, Claude, Codex};

    use crate::db::agents::{self, AutoPlan, ChannelAssignment, ConversationRoute};
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;

    for target in [Codex, Antigravity] {
        isolated(async {
            let id = COMMAND_CHANNEL;
            let channel = ChannelId::new(id);
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let (data, registry) = receiver_with_codex(&pool).await;
            let _ = data.shared.http.cached_bot_token.set(data.token.clone());
            registry
                .register("claude".into(), data.shared.clone())
                .await;
            let receiver = crate::services::tui_o::ownership::gate("claude");
            receiver.acquired();
            let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
            let _boot = test_override::force_channels(&[(id, ClaudeTui)]);
            let _screen = Screen::both(id);
            agents::set_auto_channel_mode(&pool, id, id, true)
                .await
                .unwrap();
            change_surface(&pool, id, |saved| saved.mode = Some(Mode::Tui))
                .await
                .unwrap();
            restore_direct_mode(&pool, id).await.unwrap();
            assert_eq!(mode(&Claude, id), Ok(Mode::Tui));
            let AutoPlan::Pick(pick) =
                agents::prepare_auto_channel(&pool, id, id, &Claude, Some(1))
                    .await
                    .unwrap()
            else {
                panic!("expected a new conversation")
            };
            let choice = ChannelAssignment {
                provider: target.clone(),
                model: "gpt-5".into(),
                effort: "medium".into(),
                reason: "selected:중".into(),
            };
            assert_eq!(
                pick.finish(&pool, choice.clone()).await.unwrap(),
                ConversationRoute::Assigned(choice)
            );
            let name = target.as_str();
            let gate =
                with_boot_channels(|boot| intake_route::relay_gate(boot?, name, id)).unwrap();
            gate.acquired();
            if target == Antigravity {
                assert!(data.complete_channel_switch(channel).await.is_err());
                for message in [id + 1, id + 2] {
                    let selected = data
                        .selected(channel, channel, false, Some(message))
                        .await
                        .unwrap();
                    let source = selected.as_ref().unwrap_or(&data);
                    assert_eq!(source.provider, Claude);
                    assert!(!source.shared.ready_for_input(channel, false).await);
                    let input =
                        crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                            queue_item(id, message, 7, 1, "waiting"),
                            std::time::SystemTime::now(),
                            std::time::Instant::now(),
                        );
                    let saved = crate::services::chat::mailbox_enqueue_intervention(
                        &source.shared,
                        &source.provider,
                        channel,
                        input,
                    )
                    .await;
                    assert!(saved.enqueued && saved.persistence_error.is_none());
                }
                let runtime =
                    command_runtime_with_registry(pool.clone(), &registry, target.clone());
                runtime.settings.write().await.owner_user_id = Some(7);
                registry.register_standby(name.into(), runtime).await;
            }
            assert!(data.complete_channel_switch(channel).await.unwrap());
            let first = intake_route::route(name, id);
            if target == Antigravity {
                let next = data
                    .selected(channel, channel, false, Some(id + 3))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(next.provider, target);
                let moved = list_waiting_inputs(&next.shared.mailbox(channel))
                    .await
                    .unwrap();
                assert_eq!(
                    moved.iter().rev().map(|m| m.message_id).collect::<Vec<_>>(),
                    [id + 1, id + 2]
                );
                assert!(
                    list_waiting_inputs(&data.shared.mailbox(channel))
                        .await
                        .unwrap()
                        .is_empty()
                );
            }
            restore_direct_mode(&pool, id).await.unwrap();
            let route = intake_route::route(name, id);
            gate.close();
            receiver.close();
            set_owner_wake_for_tests(channel, previous);
            pool.close().await;
            db.drop().await;
            assert_eq!(first, intake_route::IntakeRoute::Gateway);
            assert_eq!(route, intake_route::IntakeRoute::Gateway);
        });
    }
}

#[test]
fn a_skill_typed_to_the_old_bot_runs_as_the_chosen_ai_pg() {
    isolated(async {
        use crate::commands::cancel_backstop_tests::slash_skill_for_test;
        use crate::db::agents::{channel_ai, finish_switch, insert_agent_channels_for_tests};
        use crate::domain::ids::UserId;
        use crate::domain::provider::ProviderKind::{Claude, Codex};
        use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
        let id = COMMAND_CHANNEL;
        let channel = ChannelId::new(id);
        let _routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            "disabled".as_ref(),
        );
        let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        insert_agent_channels_for_tests(&pool, "commands", Some(&id.to_string()), None).await;
        bind_command_channel(json!({"id": id.to_string()}));
        let mut config = (*crate::config_live_reload::current().unwrap()).clone();
        config.discord.channel_ai_switch = vec!["commands".into()];
        crate::config_live_reload::install(config);

        let workspace = tempfile::tempdir().unwrap();
        let workspace_path = workspace.path().display().to_string();
        let registry = Arc::new(crate::new_registry());
        let build_runtime = async |provider: ProviderKind, tag: &str| {
            let mut shared =
                crate::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
            {
                let data = Arc::get_mut(&mut shared).unwrap();
                data.provider = provider.clone();
                data.token_hash = tag.into();
                data.health_registry = Arc::downgrade(&registry);
            }
            {
                let mut settings = shared.settings.write().await;
                settings.provider = provider.clone();
                settings.owner_user_id = Some(1);
                settings.allowed_channel_ids = vec![id];
            }
            shared
                .http
                .cached_bot_token
                .set(format!("token-{tag}"))
                .unwrap();
            shared.core.lock().await.sessions.insert(
                channel,
                DiscordSession {
                    session_id: None,
                    memento_context_loaded: false,
                    selector_generation: 0,
                    memento_reflected: false,
                    current_path: Some(workspace_path.clone()),
                    history: Vec::new(),
                    pending_uploads: Vec::new(),
                    cleared: false,
                    channel_id: Some(id),
                    channel_name: None,
                    category_name: None,
                    last_active: tokio::time::Instant::now(),
                    worktree: None,
                    born_generation: 0,
                },
            );
            registry
                .register(provider.as_str().into(), shared.clone())
                .await;
            shared
        };
        let claude_shared = build_runtime(Claude, "skill-old-claude").await;
        let codex_shared = build_runtime(Codex, "skill-chosen-codex").await;

        channel_ai(&pool, id, id, &Claude, None).await.unwrap();
        channel_ai(&pool, id, id, &Claude, Some(&Codex))
            .await
            .unwrap();
        finish_switch(&pool, id, &Claude, &Codex).await.unwrap();

        *codex_shared.skills_cache.write().await = vec![("custody-check".into(), String::new())];
        let claude_data = Data {
            shared: claude_shared.clone(),
            token: "token-skill-old-claude".into(),
            provider: Claude,
        };
        let mock_codex = discord_mock::DiscordMockState::new();
        mock_codex.allow_guild_channel(id, "commands");
        slash_skill_for_test(
            &claude_data,
            channel,
            UserId::new(1),
            mock_codex.clone(),
            false,
        )
        .await;

        let claude_after_first =
            crate::services::chat::status::queue_texts(&claude_shared, id).await;
        let codex_after_first = crate::services::chat::status::queue_texts(&codex_shared, id).await;
        assert!(claude_after_first.is_empty(), "{claude_after_first:?}");
        assert_eq!(codex_after_first.len(), 1);
        assert!(
            codex_after_first[0].starts_with("Use the local Codex skill `/custody-check` now."),
            "{codex_after_first:?}"
        );
        let posts_first: Vec<String> = mock_codex
            .channel_posts
            .lock()
            .unwrap()
            .iter()
            .map(|(_, content)| content.clone())
            .collect();
        assert!(
            posts_first
                .iter()
                .any(|content| content == "스킬 실행 요청 · `/custody-check`"),
            "{posts_first:?}"
        );

        channel_ai(&pool, id, id, &Codex, Some(&Claude))
            .await
            .unwrap();
        finish_switch(&pool, id, &Codex, &Claude).await.unwrap();

        *claude_shared.skills_cache.write().await = vec![("custody-check".into(), String::new())];
        let codex_data = Data {
            shared: codex_shared.clone(),
            token: "token-skill-chosen-codex".into(),
            provider: Codex,
        };
        let mock_claude = discord_mock::DiscordMockState::new();
        mock_claude.allow_guild_channel(id, "commands");
        slash_skill_for_test(
            &codex_data,
            channel,
            UserId::new(1),
            mock_claude.clone(),
            false,
        )
        .await;

        let claude_after_second =
            crate::services::chat::status::queue_texts(&claude_shared, id).await;
        let codex_after_second =
            crate::services::chat::status::queue_texts(&codex_shared, id).await;
        assert_eq!(codex_after_second, codex_after_first);
        assert_eq!(claude_after_second.len(), 1);
        assert!(
            claude_after_second[0].starts_with("Execute the skill `/custody-check` now.")
                && claude_after_second[0]
                    .contains("Use the Skill tool with skill=\"custody-check\"."),
            "{claude_after_second:?}"
        );
        let posts_second: Vec<String> = mock_claude
            .channel_posts
            .lock()
            .unwrap()
            .iter()
            .map(|(_, content)| content.clone())
            .collect();
        assert!(
            posts_second
                .iter()
                .any(|content| content == "스킬 실행 요청 · `/custody-check`"),
            "{posts_second:?}"
        );

        claude_shared.mailboxes.remove_fixture_for_test(channel);
        codex_shared.mailboxes.remove_fixture_for_test(channel);
        set_owner_wake_for_tests(channel, previous);
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn skill_autocomplete_reads_chosen_ais_auth_and_skills_after_switch_pg() {
    isolated(async {
        use crate::db::agents::{channel_ai, finish_switch, insert_agent_channels_for_tests};
        use crate::domain::provider::ProviderKind::{Claude, Codex};

        let rig = Rig::new().await;
        let id = discord_mock::CHANNEL_ID;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        insert_agent_channels_for_tests(&pool, "commands", Some(&id.to_string()), None).await;
        bind_command_channel(json!({"id": id.to_string()}));
        let mut config = (*crate::config_live_reload::current().unwrap()).clone();
        config.discord.channel_ai_switch = vec!["commands".into()];
        crate::config_live_reload::install(config);

        let registry = Arc::new(crate::new_registry());
        let build_runtime = async |provider: ProviderKind, tag: &str| {
            let mut shared =
                crate::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
            {
                let data = Arc::get_mut(&mut shared).unwrap();
                data.provider = provider.clone();
                data.token_hash = tag.into();
                data.health_registry = Arc::downgrade(&registry);
            }
            {
                let mut settings = shared.settings.write().await;
                settings.provider = provider.clone();
                settings.owner_user_id = Some(42);
                settings.allowed_channel_ids = vec![id];
            }
            shared
                .http
                .cached_bot_token
                .set(format!("token-{tag}"))
                .unwrap();
            registry
                .register(provider.as_str().into(), shared.clone())
                .await;
            shared
        };
        let claude_shared = build_runtime(Claude, "ac-old-claude").await;
        let codex_shared = build_runtime(Codex, "ac-chosen-codex").await;

        *claude_shared.skills_cache.write().await =
            vec![("doctor".into(), "Claude 전용 진단".into())];
        *codex_shared.skills_cache.write().await =
            vec![("codex-only".into(), "Codex 전용 스킬".into())];

        channel_ai(&pool, id, id, &Claude, None).await.unwrap();
        channel_ai(&pool, id, id, &Claude, Some(&Codex))
            .await
            .unwrap();
        finish_switch(&pool, id, &Claude, &Codex).await.unwrap();

        let claude_data = Data {
            shared: claude_shared.clone(),
            token: "token-ac-old-claude".into(),
            provider: Claude,
        };
        let switched = rig.invoke(&claude_data, "skill", Some(("skill", ""))).await;
        let values: Vec<_> = switched["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["value"].as_str().unwrap())
            .collect();
        assert!(values.contains(&"codex-only"), "{values:?}");
        assert!(!values.contains(&"doctor"), "{values:?}");

        codex_shared.settings.write().await.owner_user_id = Some(7);
        let denied = rig.invoke(&claude_data, "skill", Some(("skill", ""))).await;
        assert_eq!(denied["choices"], json!([]));
        assert!(
            rig.replies.lock().unwrap().is_empty(),
            "autocomplete must not send messages"
        );

        pool.close().await;
        db.drop().await;
    });
}
