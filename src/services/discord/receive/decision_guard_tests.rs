use crate::services::chat::ids;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use poise::serenity_prelude as serenity;
use serde_json::json;

use crate::db::decision_forums::{ForumState, store};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::provider::ProviderKind;
use crate::services::chat::terminal::relay_e2e::discord_mock;
use crate::services::chat::{Data, input};

const GUILD: u64 = 96_326_000_999;
const FORUM: u64 = 940_821_100_000_001;
const ELSEWHERE: u64 = 940_821_100_000_002;
const UNDER_FORUM: u64 = 940_821_100_000_003;
const UNDER_ELSEWHERE: u64 = 940_821_100_000_004;

async fn discord_http(request: Request<Body>) -> Response {
    let path = request.uri().path();
    let id = (path.strip_prefix("/api/v10/channels/")).and_then(|id| id.parse::<u64>().ok());
    let Some(id) = id.filter(|_| request.method() == Method::GET) else {
        let unknown = json!({"message": "unexpected fixture endpoint", "code": 0});
        return (StatusCode::NOT_FOUND, axum::Json(unknown)).into_response();
    };
    let parent = match id {
        UNDER_FORUM => Some(FORUM),
        UNDER_ELSEWHERE => Some(ELSEWHERE),
        _ => None,
    };
    let channel = match parent {
        Some(parent) => json!({"id": id.to_string(), "type": 11, "guild_id": GUILD.to_string(),
            "name": "thread", "parent_id": parent.to_string(), "owner_id": "1",
            "message_count": 0, "member_count": 1,
            "thread_metadata": {"archived": false, "locked": false,
                "auto_archive_duration": 1440, "archive_timestamp": "2026-10-12T00:00:00Z"}}),
        None => json!({"id": id.to_string(), "type": 0, "guild_id": GUILD.to_string(),
            "name": "parent", "position": 0, "permission_overwrites": [], "nsfw": false,
            "parent_id": null}),
    };
    axum::Json(channel).into_response()
}

#[tokio::test]
async fn decision_forum_message_stops_at_the_gate_before_agent_intake_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let ready = ForumState::Ready(FORUM.to_string());
    store(&pool, GUILD, 1, "decision", &ready).await.unwrap();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    let (_, gateway_url, gateway) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().fallback(discord_http);
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let ctx = discord_mock::serenity_context(proxy, gateway_url).await;
    let data = Arc::new(Data {
        shared: shared.clone(),
        token: "test-token".into(),
        provider: ProviderKind::Claude,
    });
    let mut reached = Vec::new();
    for (thread, id) in [
        (UNDER_FORUM, 940_821_100_000_011_u64),
        (UNDER_ELSEWHERE, 940_821_100_000_012),
    ] {
        let mut message = discord_mock::user_message(id, "operator reply");
        message.channel_id = serenity::ChannelId::new(thread);
        message.guild_id = Some(serenity::GuildId::new(GUILD));
        let event = serenity::FullEvent::Message {
            new_message: message,
        };
        let (task_ctx, task_data) = (ctx.clone(), data.clone());
        let mut handled = tokio::spawn(async move {
            let _ = input::handle_event(&task_ctx, &event, &task_data).await;
        });
        if tokio::time::timeout(Duration::from_secs(10), &mut handled)
            .await
            .is_err()
        {
            handled.abort();
        }
        let entered = shared
            .dispatch
            .intake_dedup
            .contains_key(&format!("mid:{id}"));
        reached.push(entered);
    }
    assert_eq!(
        reached,
        [false, true],
        "under the forum: no intake; under another parent: intake"
    );
    http.abort();
    gateway.abort();
    pool.close().await;
    db.drop().await;
}

#[test]
fn remote_mailbox_commits_before_local_dedup_and_accepts_the_same_message_once_pg() {
    use crate::services::chat::session_termination::route_tests;
    if !route_tests::in_child(concat!(
        module_path!(),
        "::remote_mailbox_commits_before_local_dedup_and_accepts_the_same_message_once_pg"
    )) {
        return;
    }
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(remote_mailbox_case)
        .unwrap()
        .join()
        .unwrap();
}

fn remote_mailbox_case() {
    use crate::domain::{agent_handoff::AgentHandoffChannelKind, bot_role::UtilityBotRole};
    use crate::services::chat::command_audit::CommandActor;
    use crate::services::chat::handoff::{AgentCommandRequest, send_agent_handoff};
    use crate::services::chat::mailbox_snapshot;
    use crate::services::chat::session_termination::route_tests;
    use crate::services::chat::{
        outbound::{send_gate, send_to_agent},
        status::runtime_registry::publish_runtime_registry,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use adk_runtime::services::remote_agent_mailbox as mailbox;
    use futures::StreamExt;

    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    route_tests::current_thread().block_on(Box::pin(async {
        let database = TestPostgresDb::create().await;
        let pool = database.connect_and_migrate().await;
        let (_, gateway_url, gateway) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let posts = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let recorded = posts.clone();
        let notices = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ingress_posts = notices.clone();
        let history = Arc::new(std::sync::Mutex::new(Vec::<serenity::Message>::new()));
        let visible = history.clone();
        let expose = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readable = expose.clone();
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let refuse = Arc::new(AtomicBool::new(false));
        let refused = refuse.clone();
        let lose_ack = Arc::new(AtomicBool::new(false));
        let lost = lose_ack.clone();
        let api = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_DISCORD_API_BASE_URL", std::ffi::OsStr::new(&proxy),
        );
        let (reply_a, reply_b, reply_pull) = (206, 207, 208);
        let channel = serenity::ChannelId::new(940_632_609_000_000);
        let second = serenity::ChannelId::new(channel.get() + 2);
        let pull = serenity::ChannelId::new(channel.get() + 10);
        let pull_ops = Arc::new(std::sync::Mutex::new(Vec::<(String,String,serde_json::Value)>::new()));
        let pull_recorded = pull_ops.clone();
        let pull_handler = move |request: Request<Body>| {
            let recorded = pull_recorded.clone();
            async move {
                if request.headers().get("authorization").and_then(|value|value.to_str().ok()) != Some("Bot fixture-c") {
                    return StatusCode::FORBIDDEN.into_response();
                }
                let method = request.method().to_string();
                let path = request.uri().path().to_owned();
                let bytes = axum::body::to_bytes(request.into_body(),8192).await.unwrap();
                let payload: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
                let mut recorded = recorded.lock().unwrap();
                let number = recorded.iter().filter(|(method,_,_)| method=="POST").count() as u64;
                recorded.push((method.clone(),path.clone(),payload.clone()));
                if method == "POST" || method == "PATCH" {
                    let id = if method=="POST" { pull.get()+1000+number } else { path.rsplit('/').next().unwrap().parse().unwrap() };
                    let mut reply=discord_mock::user_message(id,payload["content"].as_str().unwrap_or_default());
                    reply.channel_id = pull;
                    reply.guild_id = Some(serenity::GuildId::new(GUILD));
                    reply.author.id = serenity::UserId::new(reply_pull);
                    reply.author.bot = true;
                    return axum::Json(reply).into_response();
                }
                StatusCode::NO_CONTENT.into_response()
            }
        };
        let channel_unavailable = Arc::new(AtomicBool::new(false));
        let unavailable = channel_unavailable.clone();
        let make_channel_route = |target_channel: serenity::ChannelId,
                                  expected_auth: &'static str,
                                  reply_author: u64| {
            let recorded = recorded.clone();
            let ingress_posts = ingress_posts.clone();
            let history = history.clone();
            let refused = refused.clone();
            let lost = lost.clone();
            let visible = visible.clone();
            let readable = readable.clone();
            axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(payload): axum::Json<serde_json::Value>| {
                let recorded = recorded.clone();
                let ingress_posts = ingress_posts.clone();
                let history = history.clone();
                let refuse = refused.load(SeqCst);
                let lose_ack = lost.clone();
                async move {
                    let sender = headers.get("authorization").and_then(|v| v.to_str().ok());
                    if sender == Some("Bot test-token") {
                        let mut reply = discord_mock::user_message(940_632_609_100_001, payload["content"].as_str().unwrap());
                        reply.channel_id = target_channel;
                        reply.author.id = serenity::UserId::new(discord_mock::BOT_ID);
                        reply.author.bot = true;
                        ingress_posts.lock().unwrap().push(payload);
                        return axum::Json(reply).into_response();
                    }
                    if sender != Some(expected_auth) {
                        return StatusCode::FORBIDDEN.into_response();
                    }
                    if refuse {
                        return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({"message":"offline","code":0}))).into_response();
                    }
                    let mut messages = history.lock().unwrap();
                    let mut posts = recorded.lock().unwrap();
                    if payload["enforce_nonce"] == true
                        && let Some(i) = posts.iter().position(|p| p["nonce"] == payload["nonce"]) {
                        return axum::Json(messages[messages.len()-1-i].clone()).into_response();
                    }
                    let mut reply = discord_mock::user_message(940_632_609_100_002+messages.len() as u64, payload["content"].as_str().unwrap());
                    reply.author.id = serenity::UserId::new(reply_author);
                    reply.author.bot = true;
                    reply.channel_id = target_channel;
                    posts.push(payload);
                    messages.insert(0, reply.clone());
                    if messages.len() == 7 || lose_ack.swap(false, SeqCst) { return StatusCode::NO_CONTENT.into_response(); }
                    axum::Json(reply).into_response()
                }
            }).get(move || {
                let history = visible.clone();
                let show = readable.load(std::sync::atomic::Ordering::SeqCst);
                async move {
                    axum::Json(if show {
                        history.lock().unwrap().iter().filter(|m| m.channel_id == target_channel).cloned().collect::<Vec<_>>()
                    } else {
                        Vec::new()
                    })
                }
            })
        };
        let app = axum::Router::new()
            .route("/api/v10/channels/{id}", axum::routing::get(move |axum::extract::Path(id): axum::extract::Path<u64>, request: Request<Body>| {
                let forbidden = id == channel.get() && unavailable.load(SeqCst);
                async move {
                    if forbidden {
                        return (StatusCode::FORBIDDEN, axum::Json(json!({"message":"unavailable","code":0}))).into_response();
                    }
                    discord_http(request).await
                }
            }))
            .route("/api/v10/users/@me", axum::routing::get(move |headers: axum::http::HeaderMap| async move {
                let id = match headers.get("authorization").and_then(|v| v.to_str().ok()) {
                    Some("Bot fixture-a") => reply_a,
                    Some("Bot fixture-b") => reply_b,
                    Some("Bot fixture-c") => reply_pull,
                    _ => return StatusCode::UNAUTHORIZED.into_response(),
                };
                axum::Json(discord_mock::discord_user_json(id, "fixture", true)).into_response()
            }))
            .route(&format!("/api/v10/channels/{channel}/messages"), make_channel_route(channel, "Bot fixture-a", reply_a))
            .route(&format!("/api/v10/channels/{second}/messages"), make_channel_route(second, "Bot fixture-b", reply_b))
            .route(&format!("/api/v10/channels/{pull}/messages"),axum::routing::post(pull_handler.clone()))
            .route(&format!("/api/v10/channels/{pull}/messages/{{*tail}}"),axum::routing::any(pull_handler))
            .fallback(discord_http);
        let http = tokio::spawn(async move { axum::serve(listener,app).await.unwrap() });
        let ctx = discord_mock::serenity_context(proxy,gateway_url).await;
        let bot = ctx.cache.current_user().id.get();
        let registration = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let replies = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let reply_address = replies.local_addr().unwrap();
        crate::runtime_layout::ensure_credential_layout(root.path()).unwrap();
        for (name, credential) in [("answer_a", "fixture-a"), ("reader", "fixture-c"), ("muse", "fixture-b"), ("provider_bot", "fixture-b"), ("legacy_slot","fixture-b")] {
            std::fs::write(crate::runtime_layout::credential_token_path(root.path(), name), credential).unwrap();
        }
        let config: crate::config::Config = serde_json::from_value(json!({
            "server": {},
            "agents":[{"id":"local","name":"Local","provider":"claude","channels":{"claude":"123"}}],
            "discord":{"bots":{"answer_a":{}, "reader":{}, "muse":{}, "no_file":{"token":"ignored-inline"}, "provider_bot":{"provider":"claude"}, "legacy_slot":{"agent":"local"}}},
            "remote_agents": {
                "bindings": [
                    {"channel_id":channel.get(),"ingress_bot_user_id":bot,"service":"pilot","reply_bot":"answer_a"},
                    {"channel_id":second.get(),"ingress_bot_user_id":bot,"service":"muse","reply_bot":"muse",
                     "publication":{"guild_id":GUILD,"reply_bot_user_id":reply_b}},
                    {"channel_id":channel.get()+3,"ingress_bot_user_id":bot,"service":"pilot"},
                    {"channel_id":channel.get()+4,"ingress_bot_user_id":bot,"service":"pilot","reply_bot":"absent"},
                    {"channel_id":channel.get()+5,"ingress_bot_user_id":bot,"service":"pilot","reply_bot":"no_file"},
                    {"channel_id":channel.get()+6,"ingress_bot_user_id":bot,"service":"pilot","reply_bot":"provider_bot"},
                    {"channel_id":channel.get()+7,"ingress_bot_user_id":bot,"service":"pilot","reply_bot":null},
                    {"channel_id":channel.get()+8,"ingress_bot_user_id":bot,"service":"pilot","reply_bot":"  "},
                    {"channel_id":channel.get()+9,"ingress_bot_user_id":bot,"service":"pilot","reply_bot":"legacy_slot"},
                    {"channel_id":pull.get(),"ingress_bot_user_id":bot,"service":"demo-pull","reply_bot":"reader",
                     "writer_user_id":discord_mock::user_message(1,"fixture").author.id.get()}
                ],
                "mailbox":{"home_node":"single-node","register":registration.local_addr().unwrap(),"replies":reply_address}
            }
        })).unwrap();
        mailbox::install(&config, true, true);
        let mut message = discord_mock::user_message(940_632_609_000_001, "  original  ");
        message.channel_id = channel;
        message.guild_id = Some(serenity::GuildId::new(96_326_000_999));
        let id = message.id.get();
        let guild = message.guild_id.unwrap().get();
        let (command, allowed, notify, unknown) = (201, 202, 203, 204);
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        registry.init_bot_tokens().await;
        crate::config_live_reload::install(config.clone());
        publish_runtime_registry(&registry);
        crate::services::chat::outbound::bot_http::clients(&registry).set_utility_bot_user_id_for_tests(UtilityBotRole::Command, command).await;
        crate::services::chat::outbound::bot_http::clients(&registry).set_utility_bot_http_for_tests(UtilityBotRole::Notify, ctx.http.clone()).await;
        let mut shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().health_registry = std::sync::Arc::downgrade(&registry);
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = Some(message.author.id.get());
            settings.allowed_channel_ids = config.remote_agents.bindings.iter().filter_map(|b| b.channel_id).collect();
            settings.allow_all_users = true;
            settings.allowed_bot_ids = vec![allowed, notify, bot, reply_a, reply_b];
            settings.allowed_user_ids = vec![unknown];
            assert!(!settings.allows_human_input(command) && !settings.allows_human_input(allowed));
        }
        let data = Data {
            shared: shared.clone(),
            token: "test-token".into(),
            provider: ProviderKind::Claude,
        };
        let assert_no_local_input = async |channel| {
            let local = mailbox_snapshot(&data.shared, ids::channel_id(channel)).await;
            assert!(!local.holds_input() && local.active_user_message_id.is_none());
        };
        for (i, disabled) in config.remote_agents.bindings.iter().skip(2).filter(|by| by.channel_id != Some(pull.get())).enumerate() {
            let mut sample = message.clone();
            let disabled_channel = serenity::ChannelId::new(disabled.channel_id.unwrap());
            sample.channel_id = disabled_channel;
            sample.id = serenity::MessageId::new(id + 20 + i as u64);
            let message_id = sample.id.get();
            input::handle_event(&ctx, &serenity::FullEvent::Message { new_message: sample }, &data).await.unwrap();
            assert!(!mailbox::historical_message(Some(&pool), message_id).await.unwrap());
            assert_no_local_input(disabled_channel).await;
        }
        for (offset, author, flagged) in [(8, command, true), (9, allowed, false)] {
            let mut sample = message.clone();
            sample.id = serenity::MessageId::new(id + offset);
            sample.author.id = serenity::UserId::new(author);
            sample.author.bot = flagged;
            input::handle_event(&ctx, &serenity::FullEvent::Message { new_message: sample }, &data).await.unwrap();
            assert!(mailbox::historical_message(Some(&pool), id + offset).await.unwrap(), "known sender {author} lost while the notify bot is unresolved");
        }
        crate::services::chat::outbound::bot_http::clients(&registry).set_utility_bot_user_id_for_tests(UtilityBotRole::Notify, notify).await;
        let mut other = message.clone();
        other.author.id = serenity::UserId::new(205);
        other.id = serenity::MessageId::new(id + 1);
        let other_id = other.id.get();
        let rejected = serenity::FullEvent::Message { new_message: other };
        input::handle_event(&ctx, &rejected, &data).await.unwrap();
        assert!(!mailbox::historical_message(Some(&pool), other_id).await.unwrap());

        for (offset, author, webhook, text) in [
            (2, bot, false, "self"),
            (13, reply_a, false, "allowlisted reply bot"),
            (3, notify, false, "notify"),
            (4, unknown, false, "unlisted bot"),
            (5, command, true, "webhook"),
            (6, allowed, false, "-# ⌨️ tool output"),
            (7, command, false, "[origin=monitor_auto_turn] ping"),
        ] {
            let mut sample = message.clone();
            sample.id = serenity::MessageId::new(id + offset);
            sample.author.id = serenity::UserId::new(author);
            sample.author.bot = true;
            sample.content = text.into();
            sample.webhook_id = webhook.then(|| serenity::WebhookId::new(301));
            input::handle_event(&ctx, &serenity::FullEvent::Message { new_message: sample }, &data).await.unwrap();
            assert!(!mailbox::historical_message(Some(&pool), id + offset).await.unwrap(), "{text}");
        }

        let mut ordinary = message.clone();
        ordinary.channel_id = serenity::ChannelId::new(channel.get() + 1);
        let agy = Data { shared: shared.clone(), token: data.token.clone(), provider: ProviderKind::Antigravity };
        let observation = super::session_runtime::observe_intake_channel(&crate::services::chat::outbound::channel::turn_io(&ctx.http), ids::channel_id(ordinary.channel_id)).await;
        assert!(!super::remote_agent::consumes(&ctx, &agy, &ordinary, &observation).await.unwrap());

        let event = serenity::FullEvent::Message { new_message: message };
        sqlx::query("ALTER TABLE remote_agent_requests ADD CONSTRAINT fixture_refuse CHECK (false) NOT VALID")
            .execute(&pool).await.unwrap();
        let mut peer = ctx.clone();
        peer.cache = Arc::new(serenity::cache::Cache::new());
        let mut ready: serenity::ReadyEvent = serde_json::from_value(json!({
            "v": 10, "user": discord_mock::discord_user_json(bot + 1, "peer", true),
            "guilds": [], "session_id": "peer", "resume_gateway_url": "wss://example.invalid",
            "shard": [0, 1], "application": {"id": (bot + 1).to_string(), "flags": 0}
        })).unwrap();
        peer.cache.update(&mut ready);
        let codex = Data { shared: shared.clone(), token: data.token.clone(), provider: ProviderKind::Codex };
        input::handle_event(&peer, &event, &codex).await.unwrap();
        assert!(notices.lock().unwrap().is_empty());
        assert!(input::handle_event(&ctx, &event, &data).await.is_err());
        let unconfirmed_title = "접수 여부 미확인";
        {
            let replies = notices.lock().unwrap();
            assert_eq!(replies.len(), 1, "a failed acceptance needs one ingress reply");
            assert_eq!(replies[0]["message_reference"]["message_id"], id.to_string());
            assert_eq!(replies[0]["embeds"][0]["title"], unconfirmed_title);
            assert_eq!(replies[0]["embeds"][0]["description"], "접수 여부를 확인하지 못했어요. 잠시 뒤 다시 보내 주세요.");
        }
        assert!(!mailbox::historical_message(Some(&pool), id).await.unwrap());
        sqlx::query("ALTER TABLE remote_agent_requests DROP CONSTRAINT fixture_refuse")
            .execute(&pool).await.unwrap();
        input::handle_event(&ctx, &event, &data).await.unwrap();
        input::handle_event(&ctx, &event, &data).await.unwrap();
        let stored: (i64, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT count(*), min(request_text), min(reply_bot_identity) FROM remote_agent_requests WHERE discord_message_id=$1",
        ).bind(id.to_string()).fetch_one(&pool).await.unwrap();
        assert_eq!(stored, (1, Some("  original  ".into()), Some(reply_a.to_string())));
        assert_eq!(notices.lock().unwrap().len(), 1, "successful deliveries must stay silent");
        let mut unreadable = discord_mock::user_message(id + 14, "channel unavailable");
        unreadable.channel_id = channel;
        unreadable.guild_id = Some(serenity::GuildId::new(guild));
        channel_unavailable.store(true, SeqCst);
        let result = input::handle_event(&ctx, &serenity::FullEvent::Message { new_message: unreadable }, &data).await;
        channel_unavailable.store(false, SeqCst);
        {
            let replies = notices.lock().unwrap();
            assert_eq!(replies.len(), 2, "channel lookup failure needs one more reply: {result:?}");
            assert_eq!(replies[1]["message_reference"]["message_id"], (id + 14).to_string());
            assert_eq!(replies[1]["embeds"][0]["title"], unconfirmed_title);
            assert_eq!(replies[1]["embeds"][0]["description"], "접수 여부를 확인하지 못했어요. 잠시 뒤 다시 보내 주세요.");
        }
        let mut secret = discord_mock::user_message(id + 41, "PASSWORD=fixture-hidden");
        secret.channel_id = channel;
        secret.guild_id = Some(serenity::GuildId::new(guild));
        input::handle_event(&ctx, &serenity::FullEvent::Message { new_message: secret }, &data).await.unwrap();
        assert!(!mailbox::historical_message(Some(&pool), id + 41).await.unwrap());
        {
            let sent = notices.lock().unwrap();
            let notice = sent.last().unwrap();
            assert_eq!(notice["embeds"][0]["description"],"비밀값이 있어 보내지 않았어요.");
            assert!(!notice.to_string().contains("fixture-hidden"));
            assert!(notice["message_reference"].is_null());
        }
        assert!(!mailbox::historical_message(Some(&pool), id + 14).await.unwrap());
        assert!(mailbox::historical_message(Some(&pool), id).await.unwrap());
        assert!(!mailbox::historical_message(Some(&pool), other_id).await.unwrap());
        assert!(mailbox::historical_message(None, id).await.is_err());
        assert_no_local_input(channel).await;
        assert!(posts.lock().unwrap().is_empty());
        assert_eq!(mailbox::local_input_excluded(Some(&pool),channel.get()+1,id).await, Ok(true));
        assert_eq!(mailbox::local_input_excluded(Some(&pool),channel.get()+1,other_id).await, Ok(false));
        assert_eq!(mailbox::local_input_excluded(None,channel.get()+1,other_id).await, Err(mailbox::Error::Storage));
        assert_eq!(mailbox::local_input_excluded(None,channel.get(),id).await, Ok(true));
        shared.http.gateway.set(crate::services::chat::outbound::bot_http::connection(ctx.clone())).ok().unwrap();
        registry.register("claude".into(), shared).await;
        let target = config.remote_agents.bindings[0].service.as_str();
        let request = AgentCommandRequest {
            from_channel_id: None,
            from_agent_id: "fixture", to_agent_id: target, message: "hello",
            channel_kind: AgentHandoffChannelKind::Cc, prefix: false,
            expect_reply: Some(false), delivery_id: None,
        };
        let missing = send_agent_handoff(&registry, &pool, request, CommandActor::ServerAdmin).await.unwrap_err();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(missing.body()["to_agent_id"], target);
        let body = json!({"role_id":target, "message":"hello"}).to_string();
        let (status, _) = send_to_agent::handle_send_to_agent(registry.as_ref(), Some(&pool), &body, CommandActor::ServerAdmin).await;
        assert_eq!(status, "404 Not Found");
        sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_cc) VALUES ('remote-bound', 'Remote', 'claude', $1)")
            .bind(channel.get().to_string()).execute(&pool).await.unwrap();
        let body = json!({"role_id":"remote-bound", "message":"hello"}).to_string();
        let (status, reply) = send_to_agent::handle_send_to_agent(registry.as_ref(), Some(&pool), &body, CommandActor::ServerAdmin).await;
        assert_eq!(status, "403 Forbidden");
        assert!(reply.contains("channel not in role-map"), "{reply}");
        assert!(posts.lock().unwrap().is_empty());
        assert!(send_gate::resolve_original_bot_http(registry.as_ref(), (channel.get(), guild, bot + 1),false).await.is_err());
        assert!(send_gate::resolve_original_bot_http(registry.as_ref(), (channel.get(), guild + 1, bot),false).await.is_err());
        assert!(send_gate::resolve_original_bot_http(registry.as_ref(), (channel.get(), guild + 1, reply_a),false).await.is_err());
        for (offset,author,text) in [(10,command,"uncertain"),(11,allowed,"reject")] {
            let mut message=discord_mock::user_message(id+offset,text);
            message.channel_id=channel;
            message.guild_id=Some(serenity::GuildId::new(guild));
            message.author.id=serenity::UserId::new(author);
            message.author.bot=true;
            let event = serenity::FullEvent::Message {new_message:message};
            input::handle_event(&ctx,&event,&data).await.unwrap();
            input::handle_event(&ctx,&event,&data).await.unwrap();
            let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM remote_agent_requests WHERE discord_message_id=$1 AND request_text=$2")
                .bind((id+offset).to_string()).bind(text).fetch_one(&pool).await.unwrap();
            assert_eq!(rows, 1, "{text}: expected one request from configured bot");
        }
        let wire = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = wire.clone();
        let registered_pull = Arc::new(tokio::sync::Notify::new());
        let notified_pull = registered_pull.clone();
        let sink=axum::Router::new().route("/requests",axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(payload):axum::Json<serde_json::Value>| {
            let observed=observed.clone();
            let notified_pull = notified_pull.clone();
            async move {
                let text=payload["text"].as_str().unwrap();
                observed.lock().unwrap().push((text.to_owned(), headers.contains_key("x-mailbox-direct")));
                if payload["service"] == "demo-pull" {
                    notified_pull.notify_one();
                    return StatusCode::ACCEPTED;
                }
                match text {
                    "uncertain" => StatusCode::BAD_GATEWAY,
                    "reject" => StatusCode::UNPROCESSABLE_ENTITY,
                    _ => {
                        let answer=json!({"request_id":payload["request_id"],"kind":"final","text":"/clear @everyone https://example.test/"});
                        let client=reqwest::Client::builder().no_proxy().build().unwrap();
                        let callback=|| client.post(format!("http://{reply_address}/replies")).json(&answer).send();
                        let (one,two)=tokio::join!(callback(),callback());
                        assert_eq!(one.unwrap().status(),StatusCode::NO_CONTENT);
                        assert_eq!(two.unwrap().status(),StatusCode::NO_CONTENT);
                        StatusCode::ACCEPTED
                    }
                }
            }
        }));
        let driver=tokio::spawn(async move { axum::serve(registration,sink).await.unwrap() });
        let mut listener=sqlx::postgres::PgListener::connect_with(&pool).await.unwrap();
        listener.listen("adk_outbox").await.unwrap();
        let mut events=listener.into_stream();
        let outbox_pool=Arc::new(pool.clone());
        drop(replies);
        let worker=tokio::spawn(mailbox::run(
            outbox_pool.clone(),
            crate::services::chat::pg_wakeup::subscribe_intake(&pool, mailbox::WAKE_TARGET, "").into_stream(),
            crate::services::chat::pg_wakeup::FALLBACK,
        ));
        await_within(async {
            loop {
                let settled: i64=sqlx::query_scalar("SELECT count(*) FROM remote_agent_requests WHERE outbox_id IS NOT NULL").fetch_one(&pool).await.unwrap();
                if settled==5 {break;}
                events.next().await.unwrap().unwrap();
            }
        },WAIT_CAP).await;
        drop(events);
        let mut rebound = config.clone();
        rebound.remote_agents.bindings[0].reply_bot = Some("muse".into());
        let delivery = Arc::new(crate::services::chat::outbound::registry::new_registry());
        delivery.init_bot_tokens().await;
        crate::config_live_reload::install(rebound.clone());
        publish_runtime_registry(&delivery);
        let drain = async |owner: &str| {
            Box::pin(crate::server::outbox_worker::drain_message_outbox_once(&outbox_pool,&delivery,owner)).await;
        };
        for owner in ["initial","successor"] {
            drain(owner).await;
        }
        rebound.discord.bots.remove("answer_a");
        let unavailable = Arc::new(crate::services::chat::outbound::registry::new_registry());
        unavailable.init_bot_tokens().await;
        crate::config_live_reload::install(rebound);
        publish_runtime_registry(&unavailable);
        unavailable.register("claude".into(), data.shared.clone()).await;
        assert!(send_gate::resolve_original_bot_http(unavailable.as_ref(), (channel.get(), guild, bot),false).await.is_ok());
        assert!(send_gate::resolve_original_bot_http(unavailable.as_ref(), (channel.get(), guild, reply_a),false).await.is_err());
        let delivered:Vec<String>=sqlx::query_scalar("SELECT state FROM remote_agent_requests r
            JOIN message_outbox o ON r.outbox_id=o.id WHERE o.status='sent' ORDER BY state").fetch_all(&pool).await.unwrap();
        assert_eq!(delivered,["delivery_unknown","final","final","final","registration_failed"]);
        for bot_text in ["uncertain", "reject"] {
            let flags: Vec<_> = wire.lock().unwrap().iter().filter(|(text,_)|text==bot_text).map(|(_, direct)| *direct).collect();
            assert_eq!(flags, [false]);
        }
        {
            let posts = posts.lock().unwrap();
            assert_eq!(posts.len(),5);
            let bodies:Vec<_>=posts.iter().map(|post|post["embeds"][0]["description"].as_str().or_else(||post["content"].as_str()).unwrap()).collect();
            assert_eq!(bodies.iter().filter(|s|s.contains("/clear @everyone https://example.test/")).count(),3);
            assert_eq!(bodies.iter().filter(|s|s.contains("다시 보내지 않아요")).count(),1);
            assert_eq!(bodies.iter().filter(|s|s.contains("요청을 전달하지 못했어요")).count(),1);
            for (post,content) in posts.iter().zip(bodies) {
                assert_eq!(post["allowed_mentions"]["parse"],json!([]));
                assert_eq!(post["allowed_mentions"]["replied_user"],json!(false));
                let expected = if content.contains("다시 보내지 않아요") {
                    Some(unconfirmed_title)
                } else if content.contains("요청을 전달하지 못했어요") {
                    Some("접수 실패")
                } else {
                    None
                };
                assert_eq!(post["embeds"][0]["title"].as_str(), expected);
                assert_eq!(post["flags"], if expected.is_some() {json!(0)} else {json!(4)});
                assert!(post["nonce"].as_str().is_some_and(|value|!value.is_empty()));
                assert_eq!(post["enforce_nonce"],json!(true));
            }
        }
        let token = uuid::Uuid::new_v4().to_string();
        let publication = uuid::Uuid::new_v4();
        let long = format!("{}{}  🧪\n@everyone", "한".repeat(1500), "한".repeat(1500));
        let client=reqwest::Client::builder().no_proxy().build().unwrap();
        let publish=|id:uuid::Uuid,text:&str| client.post(format!("http://{reply_address}/publish"))
            .json(&json!({"publication_id":id,"service":"muse","text":text})).bearer_auth(&token);
        assert_eq!(publish(publication,&long).send().await.unwrap().status(),StatusCode::FORBIDDEN);
        std::fs::write(crate::runtime_layout::credential_dir(root.path()).join("mailbox_publish_muse_token"), &token).unwrap();
        assert_eq!(client.post(format!("http://{reply_address}/publish")).json(&json!({"publication_id":publication,"service":"muse","text":long}))
            .send().await.unwrap().status(),StatusCode::FORBIDDEN);
        assert_eq!(client.post(format!("http://{reply_address}/publish")).json(&json!({"publication_id":publication,"text":long})).bearer_auth(&token)
            .send().await.unwrap().status(),StatusCode::FORBIDDEN);
        let dot_cap: serde_json::Value = client.post(format!("http://{reply_address}/capabilities")).json(&json!({})).bearer_auth(&token)
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(dot_cap["publish"], json!(false));
        let muse_cap: serde_json::Value = client.post(format!("http://{reply_address}/capabilities")).json(&json!({"service":"muse"})).bearer_auth(&token)
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(muse_cap["publish"], json!(true));
        let duplicate=|| publish(publication,&long).send();
        let (a,b)=tokio::join!(duplicate(),duplicate());
        assert_eq!(a.unwrap().status(),StatusCode::NO_CONTENT);
        assert_eq!(b.unwrap().status(),StatusCode::NO_CONTENT);
        assert_eq!(publish(publication,"changed").send().await.unwrap().status(),StatusCode::CONFLICT);
        use crate::server::mailbox_fixture::interrupted;
        interrupted(&pool,&registry,"lost-ack").await;
        assert_eq!(posts.lock().unwrap().len(),7);
        sqlx::query("UPDATE remote_agent_delivery_batches SET started_at=now()-interval '121 seconds' WHERE publication_id=$1")
            .bind(publication).execute(&pool).await.unwrap();
        interrupted(&pool,&delivery,"missing-history").await;
        assert_eq!(posts.lock().unwrap().len(),7);
        expose.store(true,std::sync::atomic::Ordering::SeqCst);
        drain("restored").await;
        {
            use crate::domain::outbound::alert_origin::{strip_operational_alert_origin,encode_origin_marker};
            let posts=posts.lock().unwrap();
            assert_eq!(posts.len(),8);
            let mut joined=String::new();
            let mut nonces=std::collections::HashSet::new();
            for post in &posts[5..] {
                let nonce=post["nonce"].as_str().unwrap();
                assert!(nonces.insert(nonce));
                assert_eq!(post["allowed_mentions"]["parse"],json!([]));
                let (body,marked)=strip_operational_alert_origin(post["content"].as_str().unwrap());
                assert!(marked);
                joined.push_str(body.strip_suffix(&encode_origin_marker(nonce)).unwrap());
            }
            assert_eq!(joined,long);
        }
        let last=posts.lock().unwrap().last().unwrap()["content"].as_str().unwrap().to_owned();
        let mut own=discord_mock::user_message(id+50,&last);
        own.channel_id=second;
        own.guild_id=Some(serenity::GuildId::new(guild));
        own.author.id=serenity::UserId::new(reply_b);
        own.author.bot=true;
        input::handle_event(&ctx,&serenity::FullEvent::Message {new_message:own},&data).await.unwrap();
        assert_no_local_input(second).await;
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM remote_agent_requests").fetch_one(&pool).await.unwrap(),5);
        let large = "😀".repeat(4000);
        let held=uuid::Uuid::new_v4();
        assert_eq!(publish(held,&large).send().await.unwrap().status(),StatusCode::NO_CONTENT);
        expose.store(false,SeqCst);
        crate::server::mailbox_fixture::stop_before_post(&pool).await;
        sqlx::query("UPDATE remote_agent_delivery_batches SET started_at=now()-interval '121 seconds' WHERE publication_id=$1")
            .bind(held).execute(&pool).await.unwrap();
        for _ in 0..5 {
            drain("past-window").await;
            sqlx::query("UPDATE message_outbox SET next_attempt_at=now() WHERE status='pending'")
                .execute(&pool).await.unwrap();
        }
        let retained:String=sqlx::query_scalar("SELECT content FROM message_outbox JOIN remote_agent_delivery_batches ON id=outbox_id WHERE publication_id=$1 AND status='held'")
            .bind(held).fetch_one(&pool).await.unwrap();
        assert_eq!(retained,large);
        assert_eq!(publish(held,&large).send().await.unwrap().status(),StatusCode::NO_CONTENT);
        let retry=uuid::Uuid::new_v4();
        assert_eq!(publish(retry,"recover after refusal").send().await.unwrap().status(),StatusCode::NO_CONTENT);
        refuse.store(true,SeqCst);
        interrupted(&pool,&registry,"refused").await;
        refuse.store(false,SeqCst);
        lose_ack.store(true,SeqCst);
        interrupted(&pool,&delivery,"ack-lost-on-retry").await;
        drain("short-restart").await;
        let recovered:Vec<String>=sqlx::query_scalar("SELECT content FROM message_outbox WHERE reason_code='remote_agent.publish' AND status='sent' AND content='recover after refusal'")
            .fetch_all(&pool).await.unwrap();
        let visible=posts.lock().unwrap().iter().filter(|p|p["content"].as_str().unwrap().contains("recover after refusal")).count();
        let race=|| publish(uuid::Uuid::new_v4(),&large).send();
        for _ in 0..8 {
            assert_eq!(race().await.unwrap().status(),StatusCode::NO_CONTENT);
        }
        assert_eq!(publish(uuid::Uuid::new_v4(),&long).send().await.unwrap().status(),StatusCode::TOO_MANY_REQUESTS);
        sqlx::query("UPDATE remote_agent_delivery_batches SET accepted_at=accepted_at-interval '61 minutes', confirmed_at=confirmed_at-interval '61 minutes'")
            .execute(&pool).await.unwrap();
        let (x,y)=tokio::join!(race(),race());
        let mut statuses=[x.unwrap().status(),y.unwrap().status()];
        statuses.sort();
        assert_eq!(statuses,[StatusCode::NO_CONTENT,StatusCode::TOO_MANY_REQUESTS]);
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM message_outbox WHERE reason_code='remote_agent.publish' AND status='pending'").fetch_one(&pool).await.unwrap(),9);
        sqlx::query("UPDATE message_outbox SET delivery_fence_checked_at=delivery_fence_checked_at-interval '61 minutes' WHERE status='held'")
            .execute(&pool).await.unwrap();
        assert_eq!(race().await.unwrap().status(),StatusCode::NO_CONTENT);
        assert_eq!(recovered,["recover after refusal"]);
        assert_eq!(visible,1);
        sqlx::query("UPDATE message_outbox SET next_attempt_at=now()+interval '1 hour' WHERE status='pending'").execute(&pool).await.unwrap();
        let pull_request = async |offset, text: &str| {
            let origin = id + offset;
            let mut prompt = discord_mock::user_message(origin,text);
            prompt.channel_id = pull;
            prompt.guild_id = Some(serenity::GuildId::new(guild));
            let event=serenity::FullEvent::Message{new_message:prompt};
            input::handle_event(&ctx,&event,&data).await.unwrap();
            input::handle_event(&ctx,&event,&data).await.unwrap();
            await_within(registered_pull.notified(),WAIT_CAP).await;
            let request: uuid::Uuid = sqlx::query_scalar("SELECT request_id FROM remote_agent_requests WHERE discord_message_id=$1")
                .bind(origin.to_string()).fetch_one(&pool).await.unwrap();
            request
        };
        let answer_pull = async |request, kind, text: &str| {
            assert_eq!(client.post(format!("http://{reply_address}/replies")).json(&json!({"request_id":request,"kind":kind,"service":"demo-pull","text":text})).send().await.unwrap().status(),StatusCode::NO_CONTENT);
        };
        let request=pull_request(100,"pickup one").await;
        drain("pull-display").await;
        let receipt=pull.get()+1000;
        {
            let ops=pull_ops.lock().unwrap();
            let posts=ops.iter().filter(|(method,_,_)|method=="POST").collect::<Vec<_>>();
            assert_eq!(posts.len(),1);
            assert_eq!(posts[0].2["message_reference"]["message_id"],(id+100).to_string());
            assert!(posts[0].2["content"].as_str().unwrap().contains("다음에 확인할 때 가져가요(10분마다). 받는 곳: fixture"));
            assert!(ops.iter().any(|(method,path,_)|method=="PUT" && path.contains(&format!("/{}/reactions/",id+100)) && path.to_ascii_uppercase().contains("%F0%9F%93%AC")));
        }
        for _ in 0..2 {
            answer_pull(request,"pickle_progress","pickup confirmed").await;
        }
        drain("pull-display").await;
        {
            let ops=pull_ops.lock().unwrap();
            assert_eq!(ops.iter().filter(|(method,_,_)|method=="POST").count(),1);
            assert!(ops.iter().any(|(method,path,body)|method=="PATCH" && path.ends_with(&receipt.to_string()) && body["content"].as_str().unwrap().contains("가져갔어요")));
        }
        answer_pull(request,"pickle_final","first answer").await;
        drain("pull-display").await;
        {
            let ops=pull_ops.lock().unwrap();
            assert_eq!(ops.iter().filter(|(method,_,_)|method=="POST").count(),2);
            assert!(ops.iter().any(|(method,path,_)|method=="DELETE" && path.ends_with(&receipt.to_string())));
        }
        let raced=pull_request(101,"pickup two").await;
        answer_pull(raced,"pickle_final","second answer").await;
        drain("pull-display").await;
        drain("pull-display").await;
        {
            let ops=pull_ops.lock().unwrap();
            assert_eq!(ops.iter().filter(|(method,_,_)|method=="POST").count(),3);
            assert!(ops.iter().any(|(method,path,_)|method=="PUT" && path.contains(&format!("/{}/reactions/",id+101)) && path.to_ascii_uppercase().contains("%E2%9C%85")));
        }
        worker.abort();
        let mut next = discord_mock::user_message(id + 12, "second channel");
        next.channel_id = second;
        next.guild_id = Some(serenity::GuildId::new(guild));
        for (offset, author, flagged) in [(42, reply_a, true), (43, unknown, false), (44, allowed, false)] {
            let mut denied = next.clone();
            denied.id = serenity::MessageId::new(id + offset);
            denied.author.id = serenity::UserId::new(author);
            denied.author.bot = flagged;
            input::handle_event(&ctx,&serenity::FullEvent::Message{new_message:denied},&data).await.unwrap();
            assert!(!mailbox::historical_message(Some(&pool),id+offset).await.unwrap());
        }
        let owner = serenity::FullEvent::Message { new_message: next };
        input::handle_event(&ctx, &owner, &data).await.unwrap();
        input::handle_event(&ctx, &owner, &data).await.unwrap();
        assert_no_local_input(second).await;
        let destinations: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT origin_channel_id, service, reply_bot_identity FROM remote_agent_requests
             WHERE discord_message_id IN ($1, $2) ORDER BY discord_message_id",
        ).bind(id.to_string()).bind((id + 12).to_string()).fetch_all(&pool).await.unwrap();
        assert_eq!(destinations, [
            (channel.to_string(), "pilot".to_owned(), reply_a.to_string()),
            (second.to_string(), "muse".to_owned(), reply_b.to_string()),
        ]);
        drop(api);
        driver.abort();
        http.abort();
        gateway.abort();
        pool.close().await;
        database.drop().await;
    }));
    drop(root);
}
