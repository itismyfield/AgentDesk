//! The gate itself keeps a message under a Decision forum out of agent intake: such a message
//! leaves no dedup entry, while the same message under any other parent goes on into intake.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use poise::serenity_prelude as serenity;
use serde_json::json;

use crate::db::decision_forums::{ForumState, store};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{Data, router};
use crate::services::provider::ProviderKind;

const GUILD: u64 = 96_326_000_999;
const FORUM: u64 = 940_821_100_000_001;
const ELSEWHERE: u64 = 940_821_100_000_002;
const UNDER_FORUM: u64 = 940_821_100_000_003;
const UNDER_ELSEWHERE: u64 = 940_821_100_000_004;

/// Both test channels are threads that name their parent; every other channel is plain text.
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
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let ready = ForumState::Ready(FORUM.to_string());
    store(&pool, GUILD, 1, "decision", &ready).await.unwrap();
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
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
            let _ = router::handle_event(&task_ctx, &event, &task_data).await;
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
    use crate::domain::{agent_handoff::AgentHandoffChannelKind, bot_role::UtilityBotRole};
    use crate::services::discord::agent_handoff::{AgentCommandRequest, send_agent_handoff};
    use crate::services::discord::command_audit::CommandActor;
    use crate::services::discord::herdr_terminate::route_tests;
    use crate::services::discord::mailbox_snapshot;
    use crate::services::discord::{
        health::HealthRegistry,
        outbound::{send_gate, send_to_agent},
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use adk_runtime::services::remote_agent_mailbox as mailbox;
    use futures::StreamExt;

    if !route_tests::in_child(concat!(
        module_path!(),
        "::remote_mailbox_commits_before_local_dedup_and_accepts_the_same_message_once_pg"
    )) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    route_tests::current_thread().block_on(async {
        let database = TestPostgresDb::create().await;
        let pool = database.connect_and_migrate().await;
        let (_, gateway_url, gateway) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let posts = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let recorded = posts.clone();
        let app = axum::Router::new()
            .route("/api/v10/channels/940632609000000/messages",
            axum::routing::post(move |axum::Json(payload): axum::Json<serde_json::Value>| {
                let recorded=recorded.clone();
                async move {
                    let mut reply=discord_mock::user_message(940_632_609_000_002,payload["content"].as_str().unwrap());
                    reply.channel_id=serenity::ChannelId::new(940_632_609_000_000);
                    recorded.lock().unwrap().push(payload);
                    axum::Json(reply)
                }
            })).fallback(discord_http);
        let http = tokio::spawn(async move { axum::serve(listener,app).await.unwrap() });
        let ctx = discord_mock::serenity_context(proxy,gateway_url).await;
        let bot = ctx.cache.current_user().id.get();
        let channel = serenity::ChannelId::new(940_632_609_000_000);
        let second = serenity::ChannelId::new(channel.get() + 2);
        let registration = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let replies = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let reply_address = replies.local_addr().unwrap();
        let config: crate::config::Config = serde_json::from_value(json!({
            "server": {},
            "remote_agents": {
                "bindings": [
                    {"channel_id":channel.get(),"ingress_bot_user_id":bot,"service":"dot"},
                    {"channel_id":second.get(),"ingress_bot_user_id":bot,"service":"grokbot"}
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
        let registry = Arc::new(HealthRegistry::new());
        registry.set_utility_bot_user_id_for_tests(UtilityBotRole::Command, command).await;
        registry.set_utility_bot_http_for_tests(UtilityBotRole::Notify, ctx.http.clone()).await;
        let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().health_registry = (&registry).into();
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = Some(message.author.id.get());
            settings.allowed_channel_ids = vec![channel.get(), second.get()];
            settings.allow_all_users = true;
            settings.allowed_bot_ids = vec![allowed, notify, bot];
            settings.allowed_user_ids = vec![unknown];
            assert!(!settings.allows_human_input(command) && !settings.allows_human_input(allowed));
        }
        let data = Data {
            shared: shared.clone(),
            token: "test-token".into(),
            provider: ProviderKind::Claude,
        };
        for (offset, author, flagged) in [(8, command, true), (9, allowed, false)] {
            let mut sample = message.clone();
            sample.id = serenity::MessageId::new(id + offset);
            sample.author.id = serenity::UserId::new(author);
            sample.author.bot = flagged;
            router::handle_event(&ctx, &serenity::FullEvent::Message { new_message: sample }, &data).await.unwrap();
            assert!(mailbox::historical_message(Some(&pool), id + offset).await.unwrap(), "known sender {author} lost while the notify bot is unresolved");
        }
        registry.set_utility_bot_user_id_for_tests(UtilityBotRole::Notify, notify).await;
        let mut other = message.clone();
        other.author.id = serenity::UserId::new(205);
        other.id = serenity::MessageId::new(id + 1);
        let other_id = other.id.get();
        let rejected = serenity::FullEvent::Message { new_message: other };
        router::handle_event(&ctx, &rejected, &data).await.unwrap();
        assert!(!mailbox::historical_message(Some(&pool), other_id).await.unwrap());

        for (offset, author, webhook, text) in [
            (2, bot, false, "self"),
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
            router::handle_event(&ctx, &serenity::FullEvent::Message { new_message: sample }, &data).await.unwrap();
            assert!(!mailbox::historical_message(Some(&pool), id + offset).await.unwrap(), "{text}");
        }

        let event = serenity::FullEvent::Message { new_message: message };
        sqlx::query("ALTER TABLE remote_agent_requests ADD CONSTRAINT fixture_refuse CHECK (false) NOT VALID")
            .execute(&pool).await.unwrap();
        assert!(router::handle_event(&ctx, &event, &data).await.is_err());
        assert!(!mailbox::historical_message(Some(&pool), id).await.unwrap());
        sqlx::query("ALTER TABLE remote_agent_requests DROP CONSTRAINT fixture_refuse")
            .execute(&pool).await.unwrap();
        router::handle_event(&ctx, &event, &data).await.unwrap();
        router::handle_event(&ctx, &event, &data).await.unwrap();
        let stored: (i64, Option<String>) = sqlx::query_as(
            "SELECT count(*), min(request_text) FROM remote_agent_requests WHERE discord_message_id=$1",
        ).bind(id.to_string()).fetch_one(&pool).await.unwrap();
        assert_eq!(stored, (1, Some("  original  ".into())));
        assert!(mailbox::historical_message(Some(&pool), id).await.unwrap());
        assert!(!mailbox::historical_message(Some(&pool), other_id).await.unwrap());
        assert!(mailbox::historical_message(None, id).await.is_err());
        assert!(mailbox_snapshot(&shared, channel).await.intervention_queue.is_empty());
        assert!(posts.lock().unwrap().is_empty());
        assert!(!shared.dispatch.intake_dedup.contains_key(&format!("mid:{id}")));
        assert_eq!(mailbox::local_input_excluded(Some(&pool),channel.get()+1,id).await, Ok(true));
        assert_eq!(mailbox::local_input_excluded(Some(&pool),channel.get()+1,other_id).await, Ok(false));
        assert_eq!(mailbox::local_input_excluded(None,channel.get()+1,other_id).await, Err(mailbox::Error::Storage));
        assert_eq!(mailbox::local_input_excluded(None,channel.get(),id).await, Ok(true));
        shared.http.cached_serenity_ctx.set(ctx.clone()).ok().unwrap();
        registry.register("claude".into(), shared).await;
        let target = config.remote_agents.bindings[0].service.as_str();
        let request = AgentCommandRequest {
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
        assert!(send_gate::resolve_original_bot_http(registry.as_ref(), (channel.get(), guild, bot + 1)).await.is_err());
        assert!(send_gate::resolve_original_bot_http(registry.as_ref(), (channel.get(), guild + 1, bot)).await.is_err());
        for (offset,author,text) in [(10,command,"uncertain"),(11,allowed,"reject")] {
            let mut message=discord_mock::user_message(id+offset,text);
            message.channel_id=channel;
            message.guild_id=Some(serenity::GuildId::new(guild));
            message.author.id=serenity::UserId::new(author);
            message.author.bot=true;
            let event = serenity::FullEvent::Message {new_message:message};
            router::handle_event(&ctx,&event,&data).await.unwrap();
            router::handle_event(&ctx,&event,&data).await.unwrap();
            let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM remote_agent_requests WHERE discord_message_id=$1 AND request_text=$2")
                .bind((id+offset).to_string()).bind(text).fetch_one(&pool).await.unwrap();
            assert_eq!(rows, 1, "{text}: expected one request from configured bot");
        }
        let wire = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let observed = wire.clone();
        let sink=axum::Router::new().route("/requests",axum::routing::post(move |axum::Json(payload):axum::Json<serde_json::Value>| {
            let observed=observed.clone();
            async move {
                let text=payload["text"].as_str().unwrap();
                observed.lock().unwrap().push(text.to_owned());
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
        let worker=tokio::spawn(mailbox::run(outbox_pool.clone()));
        await_within(async {
            loop {
                let settled: i64=sqlx::query_scalar("SELECT count(*) FROM remote_agent_requests WHERE outbox_id IS NOT NULL").fetch_one(&pool).await.unwrap();
                if settled==5 {break;}
                events.next().await.unwrap().unwrap();
            }
        },WAIT_CAP).await;
        drop(events);
        for owner in ["initial","successor"] {
            crate::server::outbox_worker::drain_message_outbox_once(&outbox_pool,&registry,owner).await;
        }
        let delivered:Vec<String>=sqlx::query_scalar("SELECT state FROM remote_agent_requests r
            JOIN message_outbox o ON r.outbox_id=o.id WHERE o.status='sent' ORDER BY state").fetch_all(&pool).await.unwrap();
        assert_eq!(delivered,["delivery_unknown","final","final","final","registration_failed"]);
        assert_eq!(wire.lock().unwrap().iter().filter(|s|s.as_str()=="uncertain").count(),1);
        {
            let posts = posts.lock().unwrap();
            assert_eq!(posts.len(),5);
            let bodies:Vec<_>=posts.iter().map(|post|post["content"].as_str().unwrap()).collect();
            assert_eq!(bodies.iter().filter(|s|s.ends_with("/clear @everyone https://example.test/")).count(),3);
            assert_eq!(bodies.iter().filter(|s|s.contains("다시 보내지 않습니다")).count(),1);
            assert_eq!(bodies.iter().filter(|s|s.contains("등록하지 못했습니다")).count(),1);
            for post in posts.iter() {
                assert_eq!(post["allowed_mentions"]["parse"],json!([]));
                assert_eq!(post["allowed_mentions"]["replied_user"],json!(false));
                assert_eq!(post["flags"],json!(4));
                assert!(post["nonce"].as_str().is_some_and(|value|!value.is_empty()));
                assert_eq!(post["enforce_nonce"],json!(true));
            }
        }
        worker.abort();
        let mut next = discord_mock::user_message(id + 12, "second channel");
        next.channel_id = second;
        next.guild_id = Some(serenity::GuildId::new(guild));
        router::handle_event(&ctx, &serenity::FullEvent::Message { new_message: next }, &data).await.unwrap();
        let services: Vec<String> = sqlx::query_scalar(
            "SELECT service FROM remote_agent_requests WHERE discord_message_id IN ($1, $2) ORDER BY origin_channel_id",
        ).bind(id.to_string()).bind((id + 12).to_string()).fetch_all(&pool).await.unwrap();
        assert_eq!(services, ["dot", "grokbot"]);
        driver.abort();
        http.abort();
        gateway.abort();
        pool.close().await;
        database.drop().await;
    });
    drop(root);
}
