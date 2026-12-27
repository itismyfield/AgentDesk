use super::*;
use crate::services::cluster::node_registry::{
    ClusterRuntime, register_boot_for_tests, register_intake_worker_provider,
};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[derive(Default)]
struct Network {
    reject_ack: bool,
    delay: Duration,
    thread: bool,
    failed: bool,
    payload: bool,
    age_ms: u64,
}

struct Rig {
    node: Option<&'static str>,
    extra: Option<fn() -> poise::Command<Data, Error>>,
    ctx: serenity::Context,
    replies: Arc<std::sync::Mutex<Vec<Value>>>,
    writes: Arc<std::sync::Mutex<Vec<String>>>,
    messages: Arc<std::sync::Mutex<Vec<Value>>>,
    mock: discord_mock::DiscordMockState,
    payload: Value,
    age_ms: u64,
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
        Self::network(name, Network::default()).await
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
                        recorded.lock().unwrap().push(body);
                        if network.reject_ack {
                            axum::http::StatusCode::NOT_FOUND
                        } else {
                            axum::http::StatusCode::NO_CONTENT
                        }
                    }
                }),
            )
            .fallback(move |request: axum::http::Request<axum::body::Body>| {
                let client = client.clone();
                let backend = backend.clone();
                let extra_writes = extra_writes.clone();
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
                    if request.method() == axum::http::Method::GET {
                        tokio::time::sleep(network.delay).await;
                        if network.failed {
                            return (
                                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                axum::body::Bytes::from_static(b"{}"),
                            );
                        }
                    }
                    if method == axum::http::Method::GET
                        && request_uri_is_webhook(&uri)
                        && uri.ends_with("/messages/@original")
                    {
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
            node: None,
            extra: None,
            ctx,
            replies,
            writes,
            messages,
            mock,
            payload,
            age_ms: network.age_ms,
            servers: vec![server, frontend],
        }
    }

    async fn invoke(&self, data: &Data, name: &str, focused: Option<(&str, &str)>) -> Value {
        self.invoke_inner(data, name, focused, focused.is_some())
            .await
    }

    #[cfg(unix)]
    async fn invoke_cancel(&self, data: &Data, id: Option<&str>) -> Value {
        let _ = data.shared.http.cached_serenity_ctx.set(self.ctx.clone());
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
        let registry = Arc::new(health::HealthRegistry::new());
        let _ = data.shared.http.cached_bot_token.set(data.token.clone());
        registry
            .register_standby("claude".into(), data.shared.clone())
            .await;
        let cluster = ClusterRuntime::test_node(node, node == "desk-A");
        CommandBot::new(registry, cluster, serenity::GuildId::new(COMMAND_GUILD))
    }

    async fn ready(&self, data: &Data) {
        let data_about_bot = serde_json::from_value(json!({
            "v": 10, "user": discord_mock::discord_user_json(discord_mock::BOT_ID, "queue-bot", true),
            "guilds": [], "session_id": "command", "resume_gateway_url": "wss://example.invalid",
            "shard": [0, 1], "application": {"id": discord_mock::BOT_ID.to_string(), "flags": 0}
        }))
        .unwrap();
        serenity::Framework::dispatch(
            &self.command_bot(data).await,
            self.ctx.clone(),
            serenity::FullEvent::Ready { data_about_bot },
        )
        .await;
    }

    async fn invoke_inner(
        &self,
        data: &Data,
        name: &str,
        focused: Option<(&str, &str)>,
        autocomplete: bool,
    ) -> Value {
        let mut commands = run_bot_build_slash_commands();
        commands.extend(self.extra.map(|command| command()));
        let options = run_bot_framework_options(commands);
        let registered = options.commands.iter().find(|c| c.name == name).unwrap();
        let command_tree = [registered];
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
        let millis = chrono::Utc::now().timestamp_millis() as u64 - self.age_ms;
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
                ChannelId::new(COMMAND_CHANNEL + u64::from(payload.parent_id.is_some()));
            payload.id = interaction.channel_id;
            let mut bot = self.command_bot(data).await;
            bot.manager = Some(manager);
            let interaction = serenity::Interaction::Command(interaction);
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
                    || self.writes.lock().unwrap().is_empty(),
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
    Data {
        shared: crate::services::discord::make_shared_data_for_tests(),
        token: "fixture-token".into(),
        provider,
    }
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
        let data = data(ProviderKind::Claude);
        let commands: [(fn() -> poise::Command<Data, Error>, _, _, _); 3] = [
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
                "Cannot parse `셋` as argument",
            ),
            (panicking_command, "fixture-panic", None, "Internal error"),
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
fn model_slash_preserves_the_configuration_embed_and_controls() {
    isolated(async {
        let rig = Rig::new().await;
        let data = data(ProviderKind::Claude);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let result = rig.invoke(&data, "model", None).await;
        assert_eq!(result["allowed"], true);
        let replies = result["replies"].as_array().unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["type"], 4);
        let card = &replies[0]["data"];
        assert_eq!(card["flags"].as_u64().unwrap_or(0) & 4, 0);
        assert_eq!(card["embeds"][0]["title"], "Model Picker");
        assert!(!card["components"].as_array().unwrap().is_empty());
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

#[test]
fn registered_session_autocomplete_reads_scoped_transcripts_and_caps_results_pg() {
    isolated(session_catalog_fixture(Network::default(), false, false));
}

#[test]
fn slow_session_discovery_returns_partial_results_before_the_shared_deadline_pg() {
    isolated(session_catalog_fixture(
        Network {
            delay: Duration::from_millis(400),
            ..Default::default()
        },
        true,
        false,
    ));
}

#[cfg(unix)]
#[test]
fn registered_resume_autocomplete_finds_nameless_herdr_channel_by_row_identity_pg() {
    isolated(session_catalog_fixture(Network::default(), false, true));
}

async fn session_catalog_fixture(network: Network, slow: bool, hosted: bool) {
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
    let data = Data {
        shared: crate::services::discord::make_shared_data_for_tests_with_storage(Some(
            pool.clone(),
        )),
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
    let key = crate::services::discord::adk_session::build_adk_session_key(
        &data.shared,
        ChannelId::new(discord_mock::CHANNEL_ID),
        &data.provider,
        None,
    )
    .await
    .unwrap();
    let _hosts = hosted.then(|| {
        crate::config::session_hosts::force_for_test(
            Some("resume-autocomplete-node"),
            &[(discord_mock::CHANNEL_ID, "resume-autocomplete-node")],
        )
    });
    if hosted {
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
            crate::services::discord::adk_session::build_adk_session_key(
                &data.shared,
                channel,
                &data.provider,
                None
            )
            .await
            .is_none()
        );
        assert_eq!(
            crate::services::discord::session_locator::current_row(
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
    } else {
        sqlx::query("INSERT INTO sessions (session_key, provider, status, channel_id, cwd) VALUES ($1, 'claude', 'disconnected', $2, $3)")
                .bind(key).bind(discord_mock::CHANNEL_ID.to_string()).bind(cwd.to_str().unwrap())
                .execute(&pool).await.unwrap();
    }
    let rig = Rig::network("example-cc", network).await;
    let _delay = slow.then(|| {
        crate::services::session_resume::catalog::delay_previews_for_tests(
            directory.clone(),
            Duration::from_millis(90),
        )
    });
    crate::services::session_resume::catalog::scope_claude_home_for_tests(home, async {
        if slow {
            let result = tokio::time::timeout(
                Duration::from_millis(2750),
                rig.invoke(&data, "resume", Some(("session_id", ""))),
            )
            .await
            .unwrap();
            let choices = result["choices"].as_array().unwrap();
            assert!(
                !choices.is_empty() && choices.len() < 25,
                "expected partial results: {choices:?}"
            );
            return;
        }
        let prefix = rig
            .invoke(&data, "resume", Some(("session_id", "작업-0")))
            .await;
        let choices = prefix["choices"].as_array().unwrap();
        assert_eq!(choices.len(), 10);
        assert!(
            choices
                .iter()
                .all(|choice| uuid::Uuid::parse_str(choice["value"].as_str().unwrap()).is_ok())
        );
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
        let target = "fed00000-0000-0000-0000-000000000001";
        let transcript = directory.join(format!("{target}.jsonl"));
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
    pool.close().await;
    database.drop().await;
}

#[test]
fn wrong_provider_autocomplete_answers_empty_without_running_the_handler() {
    isolated(async {
        let rig = Rig::new().await;
        let data = data(ProviderKind::Codex);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let result = rig.invoke(&data, "skill", Some(("skill", ""))).await;
        assert_eq!(result["choices"], json!([]));
    });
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
                Box::pin(crate::services::discord::router::handle_event(
                    &rig.ctx, event, &data,
                ))
                .await
                .unwrap();
                assert_eq!(rig.replies.lock().unwrap().len(), answered);
            }
        }
    });
}

#[test]
fn registered_choices_cover_every_fixed_slash_parameter() {
    let commands = run_bot_build_slash_commands();
    for (command, parameter, expected) in [
        (
            "tool-call",
            "action",
            vec!["detail", "minimal", "off", "status"],
        ),
        ("thinking", "action", vec!["on", "off", "status"]),
        ("allowall", "action", vec!["on", "off", "status"]),
        ("usage", "period", vec!["ratelimit", "month"]),
        ("terminal", "engine", vec!["hc", "rex"]),
    ] {
        let registered = commands.iter().find(|c| c.name == command).unwrap();
        let parameter = registered
            .parameters
            .iter()
            .find(|p| p.name == parameter)
            .unwrap();
        let names: Vec<&str> = parameter
            .choices
            .iter()
            .map(|choice| choice.name.as_ref())
            .collect();
        assert_eq!(names, expected, "{command}");
        assert!(names.len() <= 25 && names.iter().all(|name| name.chars().count() <= 100));
    }
    let command = commands
        .iter()
        .find(|command| command.name == "usage-footer")
        .expect("usage-footer slash command must be registered");
    let registered = serde_json::to_value(command.create_as_slash_command().unwrap()).unwrap();
    let options = registered["options"].as_array().unwrap();
    assert_eq!(options.len(), 1);
    assert_eq!(options[0]["name"], "action");
    assert_ne!(options[0]["required"], true);
    let choices: Vec<_> = options[0]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["name"].as_str().unwrap())
        .collect();
    assert_eq!(choices, ["on", "off"]);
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
        let _codex = crate::services::turn_host::force_codex_switch_for_test(Some(true));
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
    let stored = crate::services::discord::settings::load_bot_settings(&data.token);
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
            shared: crate::services::discord::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            )),
            ..data(ProviderKind::Codex)
        };
        data.shared.settings.write().await.owner_user_id = Some(42);
        effort_model(&data, "gpt-6-luna");
        let said = rig.effort(&data, "ultra").await;
        assert_eq!(
            said,
            "effort를 바꾸지 않았습니다: 현재 채널 모델이 지원하지 않는 effort입니다: `ultra`. 모델은 그대로 유지됩니다."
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
        assert!(
            said.contains("effort 설정을 저장했습니다: `ultra`"),
            "{said}"
        );
        assert!(said.contains("다음 기동부터 적용"), "{said}");
        let ultra = Some("ultra".to_string());
        assert_eq!(effort_state(&data).await, (ultra.clone(), ultra));
        let read = crate::services::discord::commands::channel_model_and_effort;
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
                    assert!(
                        !said.contains("바꾸지 않았습니다"),
                        "{model}/{level}: {said}"
                    );
                    let saved = Some(level.to_string());
                    assert_eq!(effort_state(&data).await, (saved.clone(), saved));
                } else {
                    assert!(
                        said.starts_with("effort를 바꾸지 않았습니다"),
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
            assert!(said.contains("알 수 없는 effort 값"), "{typed}: {said}");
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
        assert!(said.contains("확인하지 못했습니다"), "{said}");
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
        assert!(
            said.contains("effort 설정을 저장했습니다: `ultra`"),
            "{said}"
        );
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
        endpoint: crate::services::herdr_launch::HerdrLaunchEndpoint {
            execution_node: owner.owner_node.clone(),
            config_key: "test".into(),
            socket_addr: "/tmp/herdr-test.sock".into(),
            herdr_session: "test".into(),
        },
        owner,
        identity: SessionIdentityKind::DiscordChannel,
        execution_nonce: uuid::Uuid::new_v4(),
        witness: crate::services::session_host::ServerWitness::for_test(1),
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
        let options = card["components"][0]["components"][0]["options"].as_array();
        let values = options.unwrap().iter().map(|option| &option["value"]);
        assert_eq!(values.collect::<Vec<_>>(), ids);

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
        assert!(said.contains("다음 턴부터 적용"), "{said}");
        let read = crate::services::discord::commands::channel_model_and_effort;
        let channel = ChannelId::new(discord_mock::CHANNEL_ID);
        let provider = ProviderKind::Antigravity;
        let (_, launched) = read(&data.shared, &provider, channel).await;
        assert_eq!(launched.as_deref(), Some("xhigh"));
        effort_model(&data, "claude-opus-5-5");
        let before = effort_state(&data).await;
        let said = rig.effort(&data, "xhigh").await;
        assert!(said.starts_with("effort를 바꾸지 않았습니다"), "{said}");
        assert_eq!(effort_state(&data).await, before);
        let (_, launched) = read(&data.shared, &provider, channel).await;
        assert_eq!(launched, None);
    });
}

const NEON_MEDIUM: &str = "gemini-4-neon-medium";

async fn agy_launch_after_effort_low(data: &Data, channel: ChannelId) -> [Option<String>; 2] {
    use crate::services::discord::commands::{channel_model_and_effort, update_channel_effort};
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
    use crate::services::discord::commands::channel_model_and_effort;
    use crate::services::discord::model_picker_interaction::persist_model_picker_notice;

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
        assert!(notice.contains("effort 대신 모델 이름의 등급"), "{notice}");
        for _ in ["first pick", "same model again"] {
            assert_eq!(agy_launch_after_effort_low(&data, thread).await[1], low);
            let (shared, provider) = (&data.shared, &data.provider);
            let model = Some(Some(NEON_MEDIUM.to_string()));
            let notice = persist_model_picker_notice(shared, &data.token, thread, provider, model)
                .await
                .unwrap();
            assert!(notice.contains("effort도 모델 이름의 등급"), "{notice}");
            assert_eq!(
                channel_model_and_effort(shared, provider, thread).await,
                (Some(NEON_MEDIUM.into()), None)
            );
        }
        let saved = crate::services::discord::settings::load_bot_settings(&data.token);
        let levels = saved.channel_effort_levels;
        assert_eq!(levels.get(&parent.to_string()), low.as_ref());
        assert_eq!(levels.get(&thread.to_string()), None);
    });
}

#[test]
fn agy_saved_model_can_be_saved_again_from_the_picker_after_effort() {
    use crate::services::discord::commands::update_channel_model_override;

    effort_fixture(async {
        let rig = Rig::new_for_channel("example-ag").await;
        let data = data(ProviderKind::Antigravity);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let ids = ["gemini-4-neon-low", NEON_MEDIUM];
        record_agy_models(41, "gemini-4-neon", &["gemini-4-neon"], &ids);
        let channel = ChannelId::new(discord_mock::CHANNEL_ID);
        let model = Some(NEON_MEDIUM.to_string());
        update_channel_model_override(&data.shared, &data.token, channel, &data.provider, model)
            .await
            .unwrap()
            .unwrap();
        let save_disabled = || async {
            rig.forget();
            let picker = rig.invoke(&data, "model", None).await;
            picker["replies"][0]["data"]["components"][1]["components"][0]["disabled"].clone()
        };
        assert_eq!(save_disabled().await, json!(true), "nothing to save");
        agy_launch_after_effort_low(&data, channel).await;
        assert_eq!(save_disabled().await, json!(false), "effort to replace");
    });
}

#[test]
fn agy_effort_chosen_after_a_graded_model_wins() {
    use crate::services::discord::commands::update_channel_model_override;

    effort_fixture(async {
        let data = data(ProviderKind::Antigravity);
        let ids = ["gemini-4-neon-low", NEON_MEDIUM];
        record_agy_models(41, "gemini-4-neon", &["gemini-4-neon"], &ids);
        let channel = ChannelId::new(8109122);
        let model = Some(NEON_MEDIUM.to_string());
        update_channel_model_override(&data.shared, &data.token, channel, &data.provider, model)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            agy_launch_after_effort_low(&data, channel).await,
            [NEON_MEDIUM, "low"].map(|value| Some(value.to_string()))
        );
    });
}

#[test]
fn slow_thread_guidance_keeps_provider_name_within_the_shared_deadline() {
    isolated(async {
        let rig = Rig::network(
            "example-cc",
            Network {
                delay: Duration::from_millis(200),
                thread: true,
                payload: true,
                age_ms: 1800,
                ..Default::default()
            },
        )
        .await;
        let result = tokio::time::timeout(
            Duration::from_millis(2750),
            rig.invoke(&data(ProviderKind::Codex), "cancel-queued", None),
        )
        .await
        .unwrap();
        let content = result["replies"][0]["data"]["content"].as_str().unwrap();
        assert!(content.contains("claude"), "{content}");
    });
}

#[test]
fn slow_thread_autocomplete_uses_remaining_time_instead_of_a_fixed_guard_cutoff() {
    isolated(async {
        let rig = Rig::network(
            "example-cc",
            Network {
                delay: Duration::from_millis(300),
                thread: true,
                ..Default::default()
            },
        )
        .await;
        let data = data(ProviderKind::Claude);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let result = tokio::time::timeout(
            Duration::from_millis(2750),
            rig.invoke(&data, "skill", Some(("skill", "health"))),
        )
        .await
        .unwrap();
        assert_eq!(result["choices"][0]["value"], "health");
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

fn registered_census(
    commands: &[poise::Command<Data, Error>],
) -> std::collections::BTreeSet<(String, String)> {
    fn visit(
        command: &Value,
        path: String,
        census: &mut std::collections::BTreeSet<(String, String)>,
    ) {
        let options = command["options"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if options.is_empty() {
            census.insert((path.clone(), "없음".into()));
        }
        if options
            .iter()
            .any(|p| matches!(p["type"].as_u64(), Some(1 | 2)))
        {
            census.insert((path.clone(), "하위 명령".into()));
        }
        for parameter in options {
            let name = parameter["name"].as_str().unwrap();
            if matches!(parameter["type"].as_u64(), Some(1 | 2)) {
                visit(parameter, format!("{path} {name}"), census);
                continue;
            }
            census.insert((path.clone(), name.into()));
            if parameter["type"] == 3 {
                let explicit_exception = matches!((path.as_str(), name), ("/skill", "args"));
                assert!(
                    parameter["autocomplete"] == true
                        || parameter["choices"]
                            .as_array()
                            .is_some_and(|c| !c.is_empty())
                        || explicit_exception,
                    "uncovered STRING parameter: {path}.{name}"
                );
            }
        }
    }
    let mut census = std::collections::BTreeSet::new();
    for command in commands {
        let registered = serde_json::to_value(command.create_as_slash_command().unwrap()).unwrap();
        visit(&registered, format!("/{}", command.name), &mut census);
    }
    census
}

#[test]
fn registered_slash_census_matches_documented_parameters_and_string_completion() {
    let document = include_str!("../../../../../docs/discord-slash-autocomplete.md");
    assert_census_matches(&run_bot_build_slash_commands(), document);
}

fn assert_census_matches(commands: &[poise::Command<Data, Error>], document: &str) {
    assert_eq!(
        registered_census(commands),
        documented_census(document),
        "slash census drift"
    );
}

fn documented_census(document: &str) -> std::collections::BTreeSet<(String, String)> {
    document
        .lines()
        .filter_map(|line| {
            let cells: Vec<_> = line.split('|').map(str::trim).collect();
            let command = cells.get(1)?.trim_matches('`');
            if !command.starts_with('/') {
                return None;
            }
            Some((
                command.to_owned(),
                cells.get(2)?.trim_matches('`').to_owned(),
            ))
        })
        .collect()
}

#[test]
fn one_deadline_is_not_renewed_between_guard_and_completion() {
    isolated(async {
        let rig = Rig::network(
            "example-cc",
            Network {
                delay: Duration::from_millis(300),
                thread: true,
                ..Default::default()
            },
        )
        .await;
        let data = data(ProviderKind::Claude);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let _busy = data.shared.skills_cache.write().await;
        let result = tokio::time::timeout(
            Duration::from_millis(2750),
            rig.invoke(&data, "skill", Some(("skill", ""))),
        )
        .await
        .expect("guard and completion must consume the same deadline");
        assert_eq!(result["choices"], json!([]));
    });
}

#[test]
fn interaction_channel_payload_routes_without_a_rest_lookup() {
    isolated(async {
        let rig = Rig::network(
            "example-cc",
            Network {
                failed: true,
                payload: true,
                ..Default::default()
            },
        )
        .await;
        let data = data(ProviderKind::Claude);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let result = rig.invoke(&data, "skill", Some(("skill", "health"))).await;
        assert_eq!(result["choices"][0]["value"], "health");
    });
}

fn request_uri_is_webhook(url: &str) -> bool {
    url.contains("/webhooks/")
}

#[cfg(unix)]
mod cancel_queued_tests;
mod tool_call_tests;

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
        shared: crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool)),
        ..data(ProviderKind::Claude)
    }
}

const COMMAND_CHANNEL: u64 = 940_487_400_011_417;
const COMMAND_GUILD: u64 = 96_326_000_999;

async fn register_desks(pool: &sqlx::PgPool) {
    register_intake_worker_provider("claude");
    for (node, role) in [
        ("desk-A", crate::config::ClusterRole::Hub),
        ("desk-B", crate::config::ClusterRole::Runner),
    ] {
        let mut cfg = crate::config::Config::default();
        cfg.cluster.instance_id = Some(node.into());
        register_boot_for_tests(pool, &cfg, role).await.unwrap();
    }
}

async fn hold_message_gateway(data: &Data, node: &str) -> crate::db::postgres::AdvisoryLockLease {
    let shared_by_both_nodes = crate::config::snapshot().unwrap();
    let mut config = (*shared_by_both_nodes).clone();
    config.cluster.instance_id = Some(node.into());
    crate::config_live_reload::install(config);
    let pool = data.shared.pg_pool.as_ref().unwrap();
    let lease =
        crate::services::discord::routine_gateway_for_test(pool, &data.shared.token_hash).await;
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
fn command_bot_only_selected_node_toggles_without_session_pg() {
    isolated(async {
        use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
        use crate::services::discord::runtime_store::usage_footer;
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
                let shown = response["messages"].to_string().contains("Public access");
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

#[test]
fn command_bot_unreadable_database_reports_failure_before_effect_pg() {
    isolated(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        pool.close().await;
        db.drop().await;
        let data = command_data(pool);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let rig = command_rig("desk-A", false).await;
        let response = rig.invoke(&data, "usage-footer", None).await;
        assert_eq!(response["replies"][0]["type"], 4);
        let notice = &response["replies"][0]["data"]["content"];
        assert!(notice.as_str().unwrap().contains("실패"));
        assert_eq!(response["messages"], json!([]));
    });
}

#[test]
fn command_bot_default_does_not_start_a_gateway() {
    isolated(async {
        let _off = crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock(
            "AGENTDESK_COMMAND_BOT",
        );
        let mut config = crate::config::Config::default();
        config.discord.guild_id = Some(discord_mock::GUILD_ID.to_string());
        let registry = Arc::new(health::HealthRegistry::new());
        let cluster = ClusterRuntime::test_node("desk-A", true);
        assert!(registry.start_command_bot(&cluster, &config).is_none());
    });
}
