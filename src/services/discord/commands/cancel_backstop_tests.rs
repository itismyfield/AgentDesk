#[cfg(test)]
use crate::domain::ids::MessageId;
use crate::domain::ids::{ChannelId, UserId};
use crate::services::chat::ids;
#[cfg(test)]
#[path = "cancel_backstop_tests/slash_clear.rs"]
mod slash_clear;
#[cfg(test)]
pub(in crate::services::chat) use slash_clear::slash_clear_for_test;

#[cfg(test)]
use crate::services::chat::status::test_support::queued_for_process;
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

use crate::services::chat::terminal::relay_e2e::discord_mock;
use crate::services::chat::{Data, Error};
#[cfg(test)]
use crate::services::turn_orchestrator::Intervention;
#[cfg(test)]
use crate::{domain::provider::ProviderKind, services::provider::CancelToken};

#[derive(Clone)]
struct ActionProxyState {
    fail_followup: bool,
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
) -> (StatusCode, axum::Json<Value>) {
    state
        .replies
        .lock()
        .expect("slash responses")
        .push(json!({"type":"followup", "data":body}));
    if state.fail_followup {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({"code":50013,"message":"Missing Permissions"})),
        );
    }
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
    (
        StatusCode::OK,
        axum::Json(response.json().await.expect("followup message")),
    )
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
        Self::with_followup_failure(mock, false).await
    }

    async fn with_followup_failure(
        mock: discord_mock::DiscordMockState,
        fail_followup: bool,
    ) -> Self {
        let (backend_url, gateway, backend) = discord_mock::start(mock).await;
        let replies = Arc::new(Mutex::new(Vec::new()));
        let state = ActionProxyState {
            fail_followup,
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

    #[cfg(test)]
    pub(super) fn initial_contents(&self) -> Vec<String> {
        self.replies
            .lock()
            .unwrap()
            .iter()
            .filter(|reply| reply["type"] == 4)
            .filter_map(|reply| reply["data"]["content"].as_str().map(str::to_string))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn followup_contents(&self) -> Vec<String> {
        let replies = self.replies.lock().expect("slash responses");
        replies
            .iter()
            .filter(|reply| reply["type"] == "followup")
            .filter_map(|reply| reply["data"]["content"].as_str().map(str::to_string))
            .collect()
    }
}

pub async fn while_switching(
    shared: &Arc<crate::services::chat::SharedData>,
    channel: ChannelId,
    during: impl Future<Output = ()>,
) {
    let author = UserId::new(7);
    let previous = shared
        .settings
        .write()
        .await
        .owner_user_id
        .replace(author.get());
    let data = Data {
        provider: shared.provider.clone(),
        shared: shared.clone(),
        token: String::new(),
    };
    let transport = ActionTransport::new(discord_mock::DiscordMockState::new()).await;
    let switch = invoke_real_slash_action_with_options(
        &transport.ctx,
        &data,
        channel,
        author,
        super::tuimode::cmd_tuimode(),
        "tuimode",
        json!([{"name":"mode","type":4,"value":0}]),
    );
    tokio::pin!(switch);
    assert!(futures::poll!(&mut switch).is_pending());
    during.await;
    shared.settings.write().await.owner_user_id = previous;
}

pub async fn slash_skill_for_test(
    data: &Data,
    channel: ChannelId,
    author: UserId,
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

#[cfg(test)]
pub(super) async fn invoke_real_slash_action(
    ctx: &serenity::Context,
    data: &Data,
    channel: ChannelId,
    author: UserId,
    command: poise::Command<Data, Error>,
    name: &str,
) -> bool {
    invoke_real_slash_action_with_options(ctx, data, channel, author, command, name, json!([]))
        .await
}

pub(super) async fn invoke_real_slash_action_with_options(
    ctx: &serenity::Context,
    data: &Data,
    channel: ChannelId,
    author: UserId,
    command: poise::Command<Data, Error>,
    name: &str,
    raw_options: Value,
) -> bool {
    slash_result(ctx, data, channel, author, command, name, raw_options)
        .await
        .unwrap()
}

async fn slash_result(
    ctx: &serenity::Context,
    data: &Data,
    channel: ChannelId,
    author: UserId,
    command: poise::Command<Data, Error>,
    name: &str,
    raw_options: Value,
) -> Result<bool, Error> {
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
    user.id = ids::sdk_user(author);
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
    match result {
        Ok(()) => Ok(has_sent_initial_response.load(Ordering::SeqCst)),
        Err(poise::FrameworkError::Command { error, .. }) => Err(error),
        Err(_) => panic!("could not dispatch {name}"),
    }
}

#[cfg(test)]
pub(super) async fn invoke_real_stop_action(
    ctx: &serenity::Context,
    data: &Data,
    channel: ChannelId,
    author: UserId,
    alias: bool,
) -> Result<bool, Error> {
    let (command, name, options) = if alias {
        (
            super::skill::cmd_skill(),
            "skill",
            json!([{"name":"skill","type":3,"value":"stop"}]),
        )
    } else {
        (super::text_commands::cmd_stop(), "stop", json!([]))
    };
    slash_result(ctx, data, channel, author, command, name, options).await
}

#[tokio::test]
async fn unauthorized_slash_actions_leave_interactions_unanswered_and_fast_mode_unchanged() {
    let mock = discord_mock::DiscordMockState::new();
    let parent = discord_mock::CHANNEL_ID;
    let thread = parent + 100;
    mock.add_thread(thread, parent);
    let transport = ActionTransport::new(mock).await;
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    shared.settings.write().await.owner_user_id = Some(42);
    let author = UserId::new(43);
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
        for channel in [parent, thread].map(ChannelId::new) {
            for command in [
                super::diagnostics::cmd_health(),
                super::diagnostics::cmd_status(),
                super::diagnostics::cmd_queue(),
                super::fast_mode::cmd_fast(),
                super::node::cmd_node(),
                super::receipt::cmd_usage(),
                super::sidecar::cmd_sidecar(),
                super::tui_passthrough::cmd_compact(),
                super::usage_footer::cmd_usage_footer(),
                super::restart::cmd_terminal(),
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

#[cfg(test)]
fn pending(author: UserId, id: MessageId) -> Intervention {
    Intervention {
        author_id: author,
        text: "queued after real slash stop".into(),
        ..queued_for_process(id.get())
    }
}

#[tokio::test]
async fn both_stop_commands_reply_once_and_clear_only_the_stopped_input_pg() {
    use crate::db::chat_cards;
    use crate::services::chat::{self, marks::TurnViewTarget, outbound::bot_http};
    use chat::queue::{
        cancel_backstop_test_support as wake, input_owner::ingress,
        waiting_inputs::list_waiting_inputs,
    };
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "stop_before_start",
        "stop before start",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let mock = discord_mock::DiscordMockState::new();
    let transport = ActionTransport::new(mock.clone()).await;
    let ctx = &transport.ctx;
    let channel = ChannelId::new(discord_mock::CHANNEL_ID);
    let author = UserId::new(discord_mock::USER_ID);
    let provider = ProviderKind::Antigravity;
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
            pool.clone(),
        ));
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    shared.settings.write().await.owner_user_id = Some(author.get());
    shared
        .http
        .gateway
        .set(bot_http::connection(ctx.clone()))
        .unwrap();
    let view = &shared.turn_view_reconciler;
    view.record_test_reactions(bot_http::test_outbound(ctx.http.clone()));
    let data = Data {
        shared: shared.clone(),
        token: "test-token".into(),
        provider,
    };
    let first = channel.get() + 101;
    let second = first + 1;
    let previous = wake::set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
    for id in [first, second] {
        let mut request = chat::input::test_fixture::intake_request(channel.get(), id);
        request.request_owner = author;
        let accepted = ingress::intake(
            &shared,
            &data.provider,
            &request,
            vec![],
            ingress::IntakeSource::Live,
        )
        .await;
        assert_eq!(accepted, Some(ingress::Intake::Accepted));
    }
    let visible = |id, emoji| {
        let target = TurnViewTarget::intake_user_message(channel, MessageId::new(id));
        view.ops()
            .iter()
            .rev()
            .find(|op| op.target == target && op.emoji == emoji)
            .is_some_and(|op| op.add)
    };
    assert!(visible(first, '⏳') && visible(second, '📬'));
    let card = json!({"createSurface":{"oneShot":true}});
    let payload = json!({"origin_id":"a2ui:pending:1", "auto_continue":"run"});
    let at = (channel.get(), None, second + 2);
    let agent = ("agent", data.provider.as_str());
    assert!(
        chat_cards::publish(&pool, "pending", at, agent, card.clone())
            .await
            .unwrap()
    );
    let click = (channel.get() as i64, at.2 as i64, author.get() as i64);
    assert!(
        chat_cards::press(
            &pool,
            "pending",
            click,
            agent.1,
            (0, None),
            card,
            Some(payload.clone())
        )
        .await
        .unwrap()
    );
    let mut answers = Vec::new();
    for message in [second + 3, second + 4] {
        let token = chat::button_cards::fixtures::answer_token(message);
        let answer = json!({"origin_id":format!("a2ui:{token}:r1:0"), "text":"네"});
        let at = (channel.get(), None, message);
        let shown = json!({"createSurface":{"oneShot":true}});
        assert!(
            chat_cards::publish(&pool, &token, at, agent, shown.clone())
                .await
                .unwrap()
        );
        let click = (channel.get() as i64, message as i64, author.get() as i64);
        let from = (0, None);
        assert!(
            chat_cards::press(
                &pool,
                &token,
                click,
                agent.1,
                from,
                shown,
                Some(answer.clone())
            )
            .await
            .unwrap()
        );
        answers.push((token, answer));
    }
    assert!(chat_cards::claim_pending(&pool, "local", &answers[1].1).await);
    let msg = discord_mock::user_message(second + 1, "!stop");
    assert!(
        super::text_commands::handle_text_command(ctx, &msg, &data, channel, "!stop")
            .await
            .unwrap()
    );
    assert!(!visible(first, '⏳') && visible(second, '📬'));
    assert!(!chat_cards::claim_pending(&pool, "local", &payload).await);
    for ((token, _), left) in answers
        .iter()
        .zip([("closed", "idle"), ("active", "unknown")])
    {
        let state: (String, String) = sqlx::query_as(
            "SELECT status,delivery_state FROM discord_chat_cards WHERE card_token=$1",
        )
        .bind(token)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(state, (left.0.to_owned(), left.1.to_owned()));
    }
    let mailbox = shared.mailbox(channel);
    let waiting = list_waiting_inputs(&mailbox).await.unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].message_id, second);
    let stopped = "시작하기 전에 멈췄어요.";
    let post = (channel.get(), stopped.to_owned());
    assert_eq!(
        mock.channel_posts.lock().unwrap().as_slice(),
        std::slice::from_ref(&post)
    );
    assert!(
        invoke_real_stop_action(ctx, &data, channel, author, false)
            .await
            .unwrap()
    );
    wake::set_owner_wake_for_tests(channel, previous);
    assert!(!visible(second, '📬'));
    assert!(list_waiting_inputs(&mailbox).await.unwrap().is_empty());
    assert_eq!(*mock.channel_posts.lock().unwrap(), [post.clone(), post]);
    assert!(transport.initial_contents().is_empty());
    assert_eq!(transport.followup_contents(), [stopped]);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn actual_stop_action_keeps_hold_and_queued_input_pg() {
    use crate::services::chat::{self, queue::cancel_backstop_test_support as wake};
    use chat::finish::test_support::{
        end_process, register_ended_process, register_running_process,
    };
    use chat::zombie_foreground_release::cancel_backstop_test_support::install_release_pause;
    use std::time::Duration;

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "cancel_command_action",
        "actual stop action",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let author = UserId::new(42);
    for (provider, id, fail, alias, replace) in [
        (ProviderKind::Claude, 60163001, true, false, false),
        (ProviderKind::Codex, 60163011, true, false, false),
        (ProviderKind::Antigravity, 60163021, true, true, false),
        (ProviderKind::Claude, 60163031, false, false, false),
        (ProviderKind::Codex, 60163041, true, true, true),
    ] {
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        shared.settings.write().await.owner_user_id = Some(author.get());
        let channel = ChannelId::new(id);
        let parent = ChannelId::new(id + 4);
        if provider == ProviderKind::Codex {
            chat::session_runtime::remember_thread_parent_for_tests(channel, parent);
            assert!(
                shared
                    .mailbox(parent)
                    .try_start_turn(Arc::new(CancelToken::new()), author, MessageId::new(id + 5))
                    .await
            );
        }
        let active_id = MessageId::new(id + 1);
        let queued_id = MessageId::new(id + 2);
        let mailbox = shared.mailbox(channel);
        let token = Arc::new(CancelToken::new());
        let child = if replace {
            register_ended_process(&token);
            None
        } else {
            Some(register_running_process(&token))
        };
        assert!(
            mailbox
                .try_start_turn(token.clone(), author, active_id)
                .await
        );
        crate::services::turn_orchestrator::test_support::admit_v2_fixture(
            &mailbox,
            channel,
            pending(author, queued_id),
            &chat::queue_persistence_context(&shared, &provider, channel),
        )
        .await
        .unwrap();
        let transport =
            ActionTransport::with_followup_failure(discord_mock::DiscordMockState::new(), fail)
                .await;
        let data = Data {
            shared,
            token: "test-token".into(),
            provider,
        };
        let kickoff = wake::KickoffCompletion::install(channel);
        let before = wake::owner_wakes(channel);
        let action = invoke_real_stop_action(&transport.ctx, &data, channel, author, alias);
        let successor = Arc::new(CancelToken::new());
        let result = if replace {
            let pause = install_release_pause(channel);
            let replace_turn = async {
                pause.wait(Duration::from_secs(5)).await;
                chat::mailbox_finish_turn_if_matches(
                    &data.shared,
                    &data.provider,
                    channel,
                    active_id,
                )
                .await;
                assert!(
                    mailbox
                        .try_start_turn(successor.clone(), author, MessageId::new(id + 3))
                        .await
                );
                pause.release();
            };
            tokio::join!(action, replace_turn).0
        } else {
            action.await
        };
        if fail {
            let error = result.unwrap_err();
            assert!(
                matches!(error.downcast_ref::<serenity::Error>(), Some(serenity::Error::Http(e)) if e.status_code() == Some(StatusCode::FORBIDDEN)),
                "{error}"
            );
        } else {
            assert!(result.unwrap());
        }
        {
            let replies = transport.replies.lock().unwrap();
            assert_eq!(replies.len(), 2);
            assert_eq!(replies[0]["type"], 5);
            assert_eq!(replies[1]["type"], "followup");
            assert_eq!(
                replies[1]["data"]["content"],
                super::stop::STOPPING_RESPONSE
            );
        }
        assert!(token.cancelled.load(Ordering::SeqCst));
        let held = mailbox.snapshot().await;
        assert_eq!(kickoff.started_requests(), 0);
        if let Some(child) = child {
            assert!(
                held.cancel_token
                    .is_some_and(|active| Arc::ptr_eq(&active, &token))
            );
            assert_eq!(held.active_user_message_id, Some(active_id));
            let previous = wake::set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
            end_process(child);
            token.note_child_exit_for_test();
            kickoff.requests_processed(1, Duration::from_secs(5)).await;
            wake::set_owner_wake_for_tests(channel, previous);
            assert_eq!(wake::owner_wakes(channel), before + 1);
            assert!(mailbox.snapshot().await.cancel_token.is_none());
        } else {
            assert!(
                held.cancel_token
                    .is_some_and(|active| Arc::ptr_eq(&active, &successor))
            );
            assert!(!successor.cancelled.load(Ordering::SeqCst));
        }
        if data.provider == ProviderKind::Codex {
            assert!(data.shared.mailbox(parent).has_active_turn().await.unwrap());
        }
        let queue = mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.clone()))
            .await
            .unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].message_id, queued_id.get());
        assert_eq!(queue[0].text, "queued after real slash stop");
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(test)]
#[path = "cancel_backstop_tests/tool_call_tests"]
mod tool_call_tests {
    use super::*;
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::chat::actions::tool_call::{cmd_thinking, cmd_tool_call};
    use crate::services::tui_o::cutover::{record_thread_child, test_override};
    use crate::services::tui_o::store::tool_card_switch::{Level, ToolCardSwitch as Display};

    async fn invoke(
        transport: &ActionTransport,
        data: &Data,
        channel: u64,
        name: &str,
        action: &str,
    ) -> Option<String> {
        let command = match name {
            "tool-call" => cmd_tool_call(),
            "thinking" => cmd_thinking(),
            _ => unreachable!(),
        };
        let choice = command.parameters[0]
            .choices
            .iter()
            .position(|c| c.name == action)
            .unwrap();
        let answered = invoke_real_slash_action_with_options(
            &transport.ctx,
            data,
            ChannelId::new(channel),
            UserId::new(42),
            command,
            name,
            json!([{"name":"action","type":4,"value":choice}]),
        )
        .await;
        let replies = std::mem::take(&mut *transport.replies.lock().unwrap());
        assert_eq!(replies.len(), usize::from(answered));
        let reply = replies.first()?;
        assert_eq!(reply["type"], 4);
        assert_eq!(
            reply["data"]["flags"].as_u64().unwrap() & 64 != 0,
            action == "status"
        );
        Some(reply["data"]["content"].as_str().unwrap().to_owned())
    }

    #[tokio::test]
    async fn claude_and_codex_save_public_toggles_and_report_private_status_metadata() {
        if !test_override::isolated_binding_case(concat!(
            module_path!(),
            "::claude_and_codex_save_public_toggles_and_report_private_status_metadata"
        )) {
            return;
        }
        let _live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        crate::config_live_reload::install(
            serde_json::from_value(json!({
                "server": {},
                "tui_o": {"tool_cards": {"default_level": "off", "default_thinking": false}}
            }))
            .unwrap(),
        );
        let root = crate::config::runtime_root().unwrap();
        let transport = ActionTransport::new(discord_mock::DiscordMockState::new()).await;
        for (parent, provider, kind) in [
            (101, ProviderKind::Claude, Some(ClaudeTui)),
            (201, ProviderKind::Codex, Some(CodexTui)),
            (301, ProviderKind::Antigravity, None),
        ] {
            let _boot = match kind {
                Some(kind) => test_override::force_channels(&[(parent, kind)]).with_screen(),
                None => crate::services::chat::catch_up::classification_order_tests::agy_boot(
                    parent, "book",
                ),
            };
            let _hosts = kind.is_none().then(|| {
                crate::config::session_hosts::force_for_test(Some("book"), &[(parent, "book")])
            });
            let data = Data {
                shared: crate::services::chat::discord_fixture::make_shared_data_for_tests(),
                token: String::new(),
                provider,
            };
            let thread = parent + 1;
            record_thread_child(&crate::domain::channel::ChannelInfo::thread_for_test(
                thread, parent,
            ));
            data.shared.settings.write().await.owner_user_id = Some(42);
            for name in ["tool-call", "thinking"] {
                let status = invoke(&transport, &data, thread, name, "status")
                    .await
                    .unwrap();
                assert!(status.contains("꺼짐 · 근거: 기본값"), "{name} {status}");
            }
            for channel in [parent, thread] {
                let call = async |action| {
                    invoke(&transport, &data, channel, "tool-call", action)
                        .await
                        .unwrap()
                };
                for (action, level) in [("off", Level::Off), ("detail", Level::Detail)] {
                    let change = call(action).await;
                    let shown = if action == "off" { "꺼짐" } else { action };
                    assert!(change.contains(shown) && change.contains("진행 중인 묶음"));
                    let stored = Display::Tool.status(&root, channel).unwrap().unwrap();
                    assert_eq!((stored.enabled, stored.by), (level, 42));
                    let status = call("status").await;
                    assert!(status.contains(&format!("도구 카드 표시: {shown} · 근거: 채널 설정")));
                    assert!(status.contains(data.provider.display_name()));
                    assert!(status.contains("<@42>"));
                }
            }
        }
    }

    #[tokio::test]
    async fn auth_rejection_has_no_reply_or_files() {
        let root = crate::config::runtime_root().unwrap();
        let _boot = test_override::force_channels(&[(101, ClaudeTui)]);
        let transport = ActionTransport::new(discord_mock::DiscordMockState::new()).await;
        let data = Data {
            shared: crate::services::chat::discord_fixture::make_shared_data_for_tests(),
            token: String::new(),
            provider: ProviderKind::Claude,
        };
        for name in ["tool-call", "thinking"] {
            for action in ["off", "status"] {
                data.shared.settings.write().await.owner_user_id = None;
                assert!(invoke(&transport, &data, 101, name, action).await.is_none());
                data.shared.settings.write().await.owner_user_id = Some(42);
                let reply = invoke(&transport, &data, 102, name, action).await.unwrap();
                assert!(reply.contains("O 출력 채널이 아니라"));
            }
        }
        assert!(!root.join("o_tool_card_switch").exists());
    }
}
