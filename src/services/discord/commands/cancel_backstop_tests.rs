mod slash_clear;
mod tool_call_tests;
pub(in crate::services::discord) use slash_clear::slash_clear_for_test;

use crate::services::discord::health::test_support::queued_for_process;
use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::routing::post;
use poise::serenity_prelude as serenity;
use serde_json::{Value, json};

use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{Data, Error};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::Intervention;

#[derive(Clone)]
struct ActionProxyState {
    backend: String,
    replies: Arc<Mutex<Vec<Value>>>,
    client: reqwest::Client,
}

async fn acknowledge(
    State(state): State<ActionProxyState>,
    axum::Json(body): axum::Json<Value>,
) -> StatusCode {
    state.replies.lock().expect("slash responses").push(body);
    StatusCode::NO_CONTENT
}

async fn followup(
    State(state): State<ActionProxyState>,
    axum::Json(body): axum::Json<Value>,
) -> axum::Json<Value> {
    state
        .replies
        .lock()
        .expect("slash responses")
        .push(json!({"type":"followup", "data":body}));
    let response = state
        .client
        .post(format!(
            "{}/api/v10/channels/{}/messages",
            state.backend,
            discord_mock::CHANNEL_ID
        ))
        .json(&body)
        .send()
        .await
        .expect("followup response");
    axum::Json(response.json().await.expect("followup message"))
}

async fn relay(State(state): State<ActionProxyState>, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    let suffix = parts.uri.path_and_query().expect("mock request path");
    let body = axum::body::to_bytes(body, 1024 * 1024)
        .await
        .expect("mock request body");
    let response = state
        .client
        .request(parts.method, format!("{}{suffix}", state.backend))
        .headers(parts.headers)
        .body(body)
        .send()
        .await
        .expect("loopback Discord request");
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.bytes().await.expect("loopback Discord response");
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

pub(super) struct ActionTransport {
    pub(super) ctx: serenity::Context,
    replies: Arc<Mutex<Vec<Value>>>,
    backend: tokio::task::JoinHandle<()>,
    frontend: tokio::task::JoinHandle<()>,
}

impl Drop for ActionTransport {
    fn drop(&mut self) {
        self.frontend.abort();
        self.backend.abort();
    }
}

impl ActionTransport {
    pub(super) async fn new(mock: discord_mock::DiscordMockState) -> Self {
        let (backend_url, gateway, backend) = discord_mock::start(mock).await;
        let replies = Arc::new(Mutex::new(Vec::new()));
        let state = ActionProxyState {
            backend: backend_url,
            replies: replies.clone(),
            client: reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("loopback proxy client"),
        };
        let app = axum::Router::new()
            .route(
                "/api/v10/interactions/{id}/{token}/callback",
                post(acknowledge),
            )
            .route("/api/v10/webhooks/{application}/{token}", post(followup))
            .fallback(relay)
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind slash proxy");
        let address = listener.local_addr().expect("slash proxy address");
        let frontend = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve slash proxy");
        });
        let ctx = discord_mock::serenity_context(format!("http://{address}"), gateway).await;
        Self {
            ctx,
            replies,
            backend,
            frontend,
        }
    }

    pub(super) fn initial_contents(&self) -> Vec<String> {
        self.replies
            .lock()
            .unwrap()
            .iter()
            .filter(|reply| reply["type"] == 4)
            .filter_map(|reply| reply["data"]["content"].as_str().map(str::to_string))
            .collect()
    }

    pub(super) fn followup_contents(&self) -> Vec<String> {
        let replies = self.replies.lock().expect("slash responses");
        replies
            .iter()
            .filter(|reply| reply["type"] == "followup")
            .filter_map(|reply| reply["data"]["content"].as_str().map(str::to_string))
            .collect()
    }
}

pub(in crate::services::discord) async fn slash_skill_for_test(
    data: &Data,
    channel: serenity::ChannelId,
    author: serenity::UserId,
    mock: discord_mock::DiscordMockState,
    registered: bool,
) -> Vec<Value> {
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().display().to_string();
    {
        let mut core = data.shared.core.lock().await;
        core.sessions.get_mut(&channel).unwrap().current_path = Some(path);
    }
    let skills = registered.then(|| ("custody-check".into(), String::new()));
    *data.shared.skills_cache.write().await = skills.into_iter().collect();
    let transport = ActionTransport::new(mock).await;
    let base = format!("{}/api/v10", transport.ctx.http.proxy.as_deref().unwrap());
    let api = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_DISCORD_API_BASE_URL",
        std::ffi::OsStr::new(&base),
    );
    let run = invoke_real_slash_action_with_options(
        &transport.ctx,
        data,
        channel,
        author,
        super::skill::cmd_skill(),
        "skill",
        json!([{"name":"skill","type":3,"value":"custody-check"}]),
    );
    assert!(crate::test_support::wait::await_within(run, std::time::Duration::from_secs(10)).await);
    drop(api);
    transport.replies.lock().unwrap().clone()
}

async fn invoke_real_stop_action(
    ctx: &serenity::Context,
    data: &Data,
    channel: serenity::ChannelId,
    author: serenity::UserId,
) {
    let command = super::control::cmd_stop();
    assert!(
        invoke_real_slash_action(ctx, data, channel, author, command, "stop").await,
        "the actual stop action must acknowledge the invocation"
    );
}

pub(super) async fn invoke_real_slash_action(
    ctx: &serenity::Context,
    data: &Data,
    channel: serenity::ChannelId,
    author: serenity::UserId,
    command: poise::Command<Data, Error>,
    name: &str,
) -> bool {
    invoke_real_slash_action_with_options(ctx, data, channel, author, command, name, json!([]))
        .await
}

pub(super) async fn invoke_real_slash_action_with_options(
    ctx: &serenity::Context,
    data: &Data,
    channel: serenity::ChannelId,
    author: serenity::UserId,
    command: poise::Command<Data, Error>,
    name: &str,
    raw_options: Value,
) -> bool {
    ctx.http.set_application_id(serenity::ApplicationId::new(
        ctx.cache.current_user().id.get(),
    ));
    let options = poise::FrameworkOptions::<Data, Error>::default();
    let (manager, _) =
        serenity::gateway::ShardManager::new(serenity::gateway::ShardManagerOptions {
            data: ctx.data.clone(),
            event_handlers: vec![],
            raw_event_handlers: vec![],
            framework: Arc::new(std::sync::OnceLock::new()),
            shard_index: 0,
            shard_init: 0,
            shard_total: 1,
            ws_url: Arc::new(tokio::sync::Mutex::new("ws://127.0.0.1:1".into())),
            cache: ctx.cache.clone(),
            http: ctx.http.clone(),
            intents: serenity::GatewayIntents::empty(),
            presence: None,
        });
    let mut user = serenity::User::default();
    user.id = author;
    user.name = "cancel-command-action".into();
    let interaction: serenity::CommandInteraction = serde_json::from_value(json!({
        "id": "60163003",
        "application_id": ctx.cache.current_user().id.get().to_string(),
        "data": {"id": "60163004", "name": name, "type": 1, "resolved": {}, "options": raw_options},
        "guild_id": null,
        "channel": null,
        "channel_id": channel.get().to_string(),
        "member": null,
        "user": user,
        "token": "cancel-action-test-token",
        "version": 1,
        "app_permissions": null,
        "locale": "en-US",
        "guild_locale": null,
        "entitlements": [],
        "context": null,
        "attachment_size_limit": 8388608
    }))
    .expect("real command interaction fixture");
    let args = interaction.data.options();
    let has_sent_initial_response = AtomicBool::new(false);
    let invocation_data: tokio::sync::Mutex<Box<dyn Any + Send + Sync>> =
        tokio::sync::Mutex::new(Box::new(()));
    let app = poise::ApplicationContext {
        interaction: &interaction,
        interaction_type: poise::CommandInteractionType::Command,
        args: &args,
        has_sent_initial_response: &has_sent_initial_response,
        framework: poise::FrameworkContext {
            serenity_context: ctx,
            options: &options,
            user_data: data,
            shard_manager: &manager,
        },
        command_tree: &[&command],
        invocation_data: &invocation_data,
        __non_exhaustive: (),
    };
    let result = command.slash_action.expect("production slash action")(app).await;
    if let Err(poise::FrameworkError::Command { error, .. }) = &result {
        eprintln!("slash action failed: {error}");
    }
    assert!(
        result.is_ok(),
        "the actual {name} body must finish successfully"
    );
    has_sent_initial_response.load(Ordering::SeqCst)
}

#[tokio::test]
async fn unauthorized_slash_actions_leave_interactions_unanswered_and_fast_mode_unchanged() {
    let mock = discord_mock::DiscordMockState::new();
    let parent = discord_mock::CHANNEL_ID;
    let thread = parent + 100;
    mock.add_thread(thread, parent);
    let transport = ActionTransport::new(mock).await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.settings.write().await.owner_user_id = Some(42);
    let author = serenity::UserId::new(43);
    let fast_modes = shared.settings.read().await.channel_fast_modes.clone();
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let data = Data {
            shared: shared.clone(),
            token: "test-token".into(),
            provider,
        };
        for channel in [parent, thread].map(serenity::ChannelId::new) {
            for command in [
                super::cmd_health(),
                super::cmd_status(),
                super::cmd_queue(),
                super::cmd_fast(),
                super::cmd_node(),
                super::cmd_usage(),
                super::cmd_sidecar(),
                super::cmd_compact(),
                super::cmd_usage_footer(),
                super::cmd_terminal(),
            ] {
                let name = command.name.clone();
                let options = if name == "terminal" {
                    json!([{"name":"engine", "type":4, "value":0}])
                } else {
                    json!([])
                };
                let answered = invoke_real_slash_action_with_options(
                    &transport.ctx,
                    &data,
                    channel,
                    author,
                    command,
                    &name,
                    options,
                )
                .await;
                assert!(
                    !answered && transport.replies.lock().unwrap().is_empty(),
                    "/{name} answered an unauthorized user on {:?}",
                    data.provider
                );
                assert_eq!(shared.settings.read().await.channel_fast_modes, fast_modes);
            }
        }
    }
}

fn pending(author: serenity::UserId, id: serenity::MessageId) -> Intervention {
    Intervention {
        author_id: author,
        text: "queued after real slash stop".into(),
        ..queued_for_process(id.get())
    }
}

#[test]
fn actual_stop_action_keeps_hold_and_queued_input_pg() {
    let root = tempfile::tempdir().expect("command runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("command action runtime");
    runtime.block_on(async {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "cancel_command_action",
            "actual stop action",
        )
        .await;
        let pool = db.connect_and_migrate_with_max_connections(4).await;
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let author = serenity::UserId::new(42);
        let channel = serenity::ChannelId::new(discord_mock::CHANNEL_ID);
        let active_id = serenity::MessageId::new(60163001);
        let queued_id = serenity::MessageId::new(60163002);
        shared.settings.write().await.owner_user_id = Some(author.get());
        let token = Arc::new(CancelToken::new());
        assert!(
            shared
                .mailbox(channel)
                .try_start_turn(token.clone(), author, active_id)
                .await
        );
        let persistence = crate::services::discord::queue_persistence_context(
            &shared,
            &ProviderKind::Claude,
            channel,
        );
        crate::services::turn_orchestrator::test_support::admit_v2_fixture(
            &shared.mailbox(channel),
            channel,
            pending(author, queued_id),
            &persistence,
        )
        .await
        .unwrap();
        let transport = ActionTransport::new(discord_mock::DiscordMockState::new()).await;
        let data = Data {
            shared: shared.clone(),
            token: "test-token".into(),
            provider: ProviderKind::Claude,
        };
        invoke_real_stop_action(&transport.ctx, &data, channel, author).await;
        {
            let replies = transport.replies.lock().expect("command responses");
            assert_eq!(replies.len(), 2);
            assert_eq!(
                replies[0]["type"], 5,
                "defer precedes asynchronous stop confirmation"
            );
            assert_eq!(replies[1]["type"], "followup");
            assert_eq!(replies[1]["data"]["content"], super::STOPPING_RESPONSE);
        }
        assert!(
            token.cancelled.load(Ordering::SeqCst),
            "the command action must publish stop for this token"
        );
        let mailbox = shared.mailbox(channel).snapshot().await;
        assert!(
            mailbox
                .cancel_token
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &token))
        );
        assert_eq!(mailbox.active_user_message_id, Some(active_id));
        let queue = shared
            .mailbox(channel)
            .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.clone()))
            .await
            .unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].message_id, queued_id.get());
        assert_eq!(queue[0].text, "queued after real slash stop");
        drop(data);
        drop(shared);
        drop(transport);
        pool.close().await;
        db.drop().await;
    });
}
