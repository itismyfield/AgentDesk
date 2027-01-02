use super::fixtures::*;
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::provider::ProviderKind;
use crate::services::chat::DiscordBotSettings;
use crate::services::chat::a2ui::OPENUI;
use crate::services::chat::cards::receipt::{ResendAttachments, app, recover};
#[cfg(unix)]
use crate::services::chat::shared_state::ClaudeTurn;
#[cfg(unix)]
use crate::services::chat::test_fixtures::GatewayEvent;
use crate::test_support::wait::{WAIT_CAP, await_within};

use axum::{
    Json,
    http::{Method, Uri},
};
use std::sync::{Mutex, atomic::Ordering};
use tokio::sync::Notify;

#[derive(Default)]
struct Mock {
    failure_card: Option<tokio::sync::oneshot::Sender<(u64, Value)>>,
    attachment_pool: Option<PgPool>,
    originals: Vec<Value>,
    original_reads: usize,
    original_failure: Option<Code>,
    sent: Vec<Value>,
    sent_paths: Vec<String>,
    deleted: Vec<String>,
    multipart: Vec<u8>,
    callbacks: Vec<Value>,
    notices: Vec<Value>,
    inputs: Vec<Value>,
    edits: Vec<Value>,
    webhook_edits: Vec<Value>,
    delivery: Option<(Code, Value)>,
    patch: Option<Code>,
    send_limit: Option<usize>,
    hold: Option<(Arc<Notify>, Arc<Notify>)>,
}

struct Fixture {
    db: TestPostgresDb,
    pool: PgPool,
    http: Arc<Http>,
    cache: RuntimeHttpCache,
    token: String,
    port: u16,
    server: tokio::task::JoinHandle<()>,
    mock: Arc<Mutex<Mock>>,
}

impl Mock {
    fn private_texts(&mut self) -> Vec<Value> {
        let callbacks = std::mem::take(&mut self.callbacks);
        let edits = std::mem::take(&mut self.webhook_edits);
        let mut texts: Vec<_> = edits
            .into_iter()
            .filter(|e| e["content"].is_string())
            .map(|e| e["content"].clone())
            .collect();
        for notice in std::mem::take(&mut self.notices) {
            assert_ne!(notice["flags"].as_u64().unwrap() & 64, 0);
            texts.push(notice["content"].clone());
        }
        if texts.is_empty() {
            assert!(callbacks.iter().all(|c| c["type"] == 6));
        }
        texts
    }
}

async fn fixture() -> Fixture {
    fixture_for(sample().snapshot()).await
}

#[cfg(unix)]
#[test]
fn card_fold_routes_only_authorized_current_menu_item_once_pg() {
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(menu_roundtrip());
    });
}

#[cfg(unix)]
async fn menu_roundtrip() {
    use crate::services::chat::decisions::discussion::REFUSED;
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    let mut config = crate::config::Config::default();
    config.agents = serde_yaml::from_str(
        "[{id: relay, name: Relay, provider: claude, channels: {claude: {id: '41'}}}]",
    )
    .unwrap();
    crate::config_live_reload::install(config);
    let mut card = sample().snapshot();
    let nodes = &mut card["createSurface"]["components"];
    nodes[0]["children"] = json!(["details", "row"]);
    nodes.as_array_mut().unwrap().extend([
        json!({"component":"Details","id":"details","summary":"정보","children":["h","ctx"]}),
        json!({"component":"Row","id":"row","children":["item","menu"]}),
        json!({"component":"Overflow","id":"menu","options":["a","b","docs"]}),
        json!({"component":"LinkButton","id":"docs","label":"문서","url":"https://example.org"}),
    ]);
    let danger = nodes
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|n| n["id"] == "b")
        .unwrap();
    danger["variant"] = json!("danger");
    let f = fixture_for(card).await;
    let posted = f.mock.lock().unwrap().sent[0].clone();
    let parts = &posted["components"][0]["components"];
    assert_eq!(parts[0]["type"], 24);
    assert_eq!(parts[0]["items"][0]["expanded"], false);
    assert_eq!(
        parts[0]["items"][0]["components"][2]["content"],
        "-# details"
    );
    let menu = &parts[1]["components"][1];
    assert_eq!(menu["type"], 25);
    let options = &menu["groups"][0]["components"];
    assert_eq!(options[1]["type"], 26);
    assert_eq!(options[1]["style"], 2);
    assert_eq!(options[2]["style"], 3);
    assert!(options[2].get("custom_id").is_none());
    let mut click = f.click(0, 0);
    click.data =
        serde_json::from_value(json!({"custom_id":options[1]["custom_id"],"component_type":26}))
            .unwrap();
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(f.pool.clone()),
    );
    shared.settings.write().await.owner_user_id = Some(9);
    let data = Data {
        shared,
        token: String::new(),
        provider: ProviderKind::Claude,
    };
    let (_, url, gateway) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let ctx = discord_mock::serenity_context(format!("http://127.0.0.1:{}", f.port), url).await;
    ctx.http.set_application_id(99.into());
    let _rest = crate::services::chat::state::test_rest::install(f.http.clone());
    super::super::local_api::with_scoped_for_tests(f.port, Some(f.pool.clone()), async {
        let mut other = click.clone();
        other.user.id = 10.into();
        assert!(component(&ctx, &other, &data).await.unwrap());
        assert_eq!(f.mock.lock().unwrap().private_texts(), [REFUSED]);
        let press = || component(&ctx, &click, &data);
        assert!(press().await.unwrap());
        assert!(f.mock.lock().unwrap().private_texts().is_empty());
        let (a, b) = tokio::join!(press(), press());
        assert!(a.unwrap() && b.unwrap());
        assert_eq!(f.mock.lock().unwrap().private_texts(), [REFUSED, REFUSED]);
    })
    .await;
    gateway.abort();
    drop(data);
    assert_eq!(f.parts()[0], parts[0]);
    let delivered = f.mock.lock().unwrap().inputs.clone();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["channel_id"], "42");
    let action: Value = serde_json::from_str(delivered[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(action["action"]["name"], "b");
    f.finish().await;
}

#[cfg(unix)]
#[test]
fn copying_raw_text_is_private_repeatable_and_never_an_input_pg() {
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(copy_roundtrip());
    });
}

#[cfg(unix)]
async fn copy_roundtrip() {
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    let mut config = crate::config::Config::default();
    config.agents = serde_yaml::from_str(
        "[{id: relay, name: Relay, provider: claude, channels: {claude: {id: '41'}}}]",
    )
    .unwrap();
    crate::config_live_reload::install(config);
    let short = "첫 줄
```raw
@everyone <@9> https://example.org
```
";
    let across = format!("{}\r\n{}", "a".repeat(1500), "😀".repeat(700));
    let parts = copy_parts(&across).unwrap();
    assert_eq!(parts[0], format!("{}\r\n", "a".repeat(1500)));
    assert_eq!(parts.concat(), across);
    let tight = format!("x\n{}", "a".repeat(9998));
    assert_eq!(copy_parts(&tight).unwrap().len(), 5);
    assert_eq!(copy_parts(&tight).unwrap().concat(), tight);
    let medium = format!(
        "{short}{}
끝",
        "😀".repeat(2200)
    );
    let long = "😀가
"
    .repeat(3000);
    for source in [short, medium.as_str(), long.as_str()] {
        let card = json!({"version":"1.0","createSurface":{
            "surfaceId":"copy","catalogId":OPENUI,"components":[
                {"id":"root","component":"Card","children":["copy-a","copy-b","copy-c"]},
                {"id":"copy-a","component":"CopyButton","label":"첫 글","text":"neighbor A"},
                {"id":"copy-b","component":"CopyButton","label":"둘째 글","text":source},
                {"id":"copy-c","component":"CopyButton","label":"셋째 글","text":"neighbor C"}
            ]
        }});
        let f = fixture_for(card).await;
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                f.pool.clone(),
            ));
        shared.settings.write().await.owner_user_id = Some(9);
        let mut data = Data {
            shared,
            token: String::new(),
            provider: ProviderKind::Claude,
        };
        let (_, url, gateway) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let ctx = discord_mock::serenity_context(format!("http://127.0.0.1:{}", f.port), url).await;
        ctx.http.set_application_id(99.into());
        let mut click = f.click(0, 1);
        click.data.custom_id = format!("a2y:{}:0:1", f.token);
        let posted = f.mock.lock().unwrap().sent[0].to_string();
        for index in 0..3 {
            assert!(posted.contains(&format!("a2y:{}:0:{index}", f.token)));
        }
        let before: Value =
            sqlx::query_scalar("SELECT to_jsonb(c) FROM discord_chat_cards c WHERE card_token=$1")
                .bind(&f.token)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        for round in 0..2 {
            if round == 1 {
                let shared =
                    crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                        Some(f.pool.clone()),
                    );
                shared.settings.write().await.owner_user_id = Some(9);
                data = Data {
                    shared,
                    token: String::new(),
                    provider: ProviderKind::Claude,
                };
            }
            assert!(component(&ctx, &click, &data).await.unwrap());
            let mut m = f.mock.lock().unwrap();
            assert_eq!(m.callbacks.len(), 1);
            assert_eq!(m.callbacks[0]["type"], 5);
            assert_ne!(m.callbacks[0]["data"]["flags"].as_u64().unwrap() & 64, 0);
            m.callbacks.clear();
            if let Some(parts) = copy_parts(source) {
                let edits = std::mem::take(&mut m.webhook_edits);
                let notices = std::mem::take(&mut m.notices);
                assert_eq!(edits.len(), 1);
                assert_eq!(notices.len() + 1, parts.len());
                let replies = edits.iter().chain(&notices);
                let actual = replies
                    .clone()
                    .map(|msg| msg["content"].as_str().unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(actual.concat(), source);
                assert!(
                    actual
                        .iter()
                        .all(|part| part.encode_utf16().count() <= 2000)
                );
                for reply in replies {
                    assert!(
                        reply["allowed_mentions"]["parse"]
                            .as_array()
                            .unwrap()
                            .is_empty()
                    );
                    assert_ne!(reply["flags"].as_u64().unwrap() & 4, 0);
                }
                assert!(
                    notices
                        .iter()
                        .all(|msg| msg["flags"].as_u64().unwrap() & 64 != 0)
                );
            } else {
                assert!(m.webhook_edits.is_empty() && m.notices.is_empty());
                assert!(
                    m.multipart
                        .windows(source.len())
                        .any(|window| window == source.as_bytes())
                );
                assert!(
                    m.multipart
                        .windows(b"copy.txt".len())
                        .any(|window| window == b"copy.txt")
                );
                m.multipart.clear();
            }
            assert!(m.inputs.is_empty());
        }
        let after: Value =
            sqlx::query_scalar("SELECT to_jsonb(c) FROM discord_chat_cards c WHERE card_token=$1")
                .bind(&f.token)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert_eq!(before, after);
        let mut other = click.clone();
        other.user.id = 10.into();
        for invalid in [
            other,
            {
                let mut wrong = click.clone();
                wrong.message.id = 10.into();
                wrong
            },
            {
                let mut stale = click.clone();
                stale.data.custom_id = format!("a2y:{}:1:1", f.token);
                stale
            },
            {
                let mut wrong = click.clone();
                wrong.channel_id = 43.into();
                wrong
            },
            {
                let mut bot = click.clone();
                bot.user.bot = true;
                bot
            },
        ] {
            assert!(component(&ctx, &invalid, &data).await.unwrap());
            assert_eq!(
                f.mock.lock().unwrap().private_texts(),
                ["지금은 이 글을 불러올 수 없어요."]
            );
        }
        data.provider = ProviderKind::Codex;
        assert!(component(&ctx, &click, &data).await.unwrap());
        assert_eq!(
            f.mock.lock().unwrap().private_texts(),
            ["지금은 이 글을 불러올 수 없어요."]
        );
        data.provider = ProviderKind::Claude;
        sqlx::query("UPDATE discord_chat_cards SET expires_at=now()-interval '1 second'")
            .execute(&f.pool)
            .await
            .unwrap();
        assert!(component(&ctx, &click, &data).await.unwrap());
        assert_eq!(
            f.mock.lock().unwrap().private_texts(),
            ["지금은 이 글을 불러올 수 없어요."]
        );
        sqlx::query("UPDATE discord_chat_cards SET created_at=now()-interval '25 hours',expires_at='9999-01-01'").execute(&f.pool).await.unwrap();
        assert!(component(&ctx, &click, &data).await.unwrap());
        assert_eq!(
            f.mock.lock().unwrap().private_texts(),
            ["지금은 이 글을 불러올 수 없어요."]
        );
        gateway.abort();
        drop(data);
        assert!(f.mock.lock().unwrap().inputs.is_empty());
        f.finish().await;
    }
}

async fn mock_http() -> (Http, u16, tokio::task::JoinHandle<()>, Arc<Mutex<Mock>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let http = poise::serenity_prelude::HttpBuilder::new("card-fixture")
        .proxy(format!("http://{addr}"))
        .ratelimiter_disabled(true)
        .build();
    let mock = Arc::new(Mutex::new(Mock::default()));
    let events = mock.clone();
    let app = axum::Router::new().fallback(
        move |method: Method,
              uri: Uri,
              headers: axum::http::HeaderMap,
              bytes: axum::body::Bytes| {
            let events = events.clone();
            async move {
                if method == Method::DELETE {
                    events.lock().unwrap().deleted.push(uri.path().to_owned());
                    return (Code::NO_CONTENT, Json(Value::Null));
                }
                if method == Method::GET {
                    if let Some(id) = uri.path().strip_prefix("/api/v10/channels/42/messages/") {
                        let mut m = events.lock().unwrap();
                        m.original_reads += 1;
                        if let Some(status) = m.original_failure {
                            let code = if status == Code::FORBIDDEN { 50001 } else { 10008 };
                            return (status, Json(json!({"message":"original unavailable","code":code})));
                        }
                        return match m.originals.iter().find(|row| row["id"] == id) {
                            Some(row) => (Code::OK, Json(row.clone())),
                            None => (Code::NOT_FOUND, Json(json!({"message":"Unknown Message","code":10008}))),
                        };
                    }
                    return match uri.path() {
                        "/api/v10/users/@me" => (Code::OK, Json(json!({"id":"99","username":"bot","discriminator":"0","bot":true}))),
                        "/api/v10/channels/42/messages" => (Code::OK, Json(json!([]))),
                        "/api/v10/channels/42" => (Code::OK, Json(json!({"id":"42","type":11,"name":"thread","guild_id":"12","parent_id":"41"}))),
                        "/api/v10/channels/86030061/messages/8" => (Code::OK, Json(json!({"components":[{"type":17,"components":[{"type":10,"content":"### t"},{"type":10,"content":"pwd"}]}]}))),
                        "/api/v10/channels/86030061" => (Code::OK, Json(json!({"id":"86030061","type":0,"name":"desk","guild_id":"12"}))),
                        "/api/v10/channels/860302" => (Code::OK, Json(json!({"id":"860302","type":11,"name":"known","guild_id":"12","parent_id":"860301"}))),
                        "/api/v10/channels/860303" => (Code::OK, Json(json!({"id":"860303","type":11,"name":"unknown","guild_id":"12"}))),
                        _ => (Code::NOT_FOUND, Json(json!({"message":"Unknown Channel","code":10003}))),
                    };
                }
                if headers
                    .get("content-type")
                    .is_some_and(|v| v.as_bytes().starts_with(b"multipart/form-data"))
                {
                    assert!(
                        method == Method::POST && uri.path() == "/api/v10/channels/42/messages"
                        || method == Method::PATCH && uri.path() == "/api/v10/webhooks/99/t/messages/@original"
                    );
                    events.lock().unwrap().multipart = bytes.to_vec();
                    let mut posted = message();
                    posted["id"] = json!("108");
                    return (Code::OK, Json(posted));
                }
                let mut body: Value = serde_json::from_slice(&bytes).unwrap();
                if let Some(resend) = body.get_mut("resend") {
                    let files: ResendAttachments = serde_json::from_value(resend.take()).unwrap();
                    let pool = events.lock().unwrap().attachment_pool.clone().unwrap();
                    let Some(prompt) = files.prepare(&pool, ChannelId::new(42)).await else {
                        return (Code::UNPROCESSABLE_ENTITY, Json(json!({"error":"attachment_unavailable"})));
                    };
                    body["text"] = json!(prompt);
                }
                let hold = events
                    .lock()
                    .unwrap()
                    .hold
                    .take_if(|_| uri.path() == "/api/agents/relay/turn/deliver");
                if let Some((entered, release)) = hold {
                    entered.notify_one();
                    release.notified().await;
                    events.lock().unwrap().inputs.push(body);
                    return (Code::OK, Json(json!({"delivery":"started"})));
                }
                let mut m = events.lock().unwrap();
                let mut status = Code::OK;
                match (method, uri.path()) {
                    (Method::POST, path) if path.starts_with("/api/v10/interactions/") => {
                        m.callbacks.push(body);
                        status = Code::NO_CONTENT;
                    }
                    (Method::POST, "/api/v10/webhooks/99/t") => m.notices.push(body),
                    (Method::PATCH, "/api/v10/webhooks/99/t/messages/@original") => {
                        m.webhook_edits.push(body.clone());
                        m.edits.push(body);
                    }
                    (Method::POST, "/api/agents/relay/turn/deliver") => {
                        m.inputs.push(body);
                        let (code, result) = m
                            .delivery
                            .clone()
                            .unwrap_or((Code::OK, json!({"delivery":"started"})));
                        return (code, Json(result));
                    }
                    (Method::POST, path @ ("/api/v10/channels/42/messages" | "/api/v10/channels/860301/messages" | "/api/v10/channels/860302/messages")) => {
                        if m.send_limit.is_some_and(|limit| m.sent.len() >= limit) {
                            return (Code::FORBIDDEN, Json(json!({"message":"Missing Access","code":50001})));
                        }
                        m.sent.push(body);
                        m.sent_paths.push(path.to_owned());
                    }
                    (Method::PATCH, path) if path.strip_prefix("/api/v10/channels/42/messages/")
                        .and_then(|id| id.parse::<u64>().ok()).is_some_and(|id| (8..=11.max(7 + m.sent.len() as u64)).contains(&id)
                            || m.originals.iter().any(|o| o["id"] == id.to_string())) => {
                        if body["content"]
                            .as_str()
                            .is_some_and(|s| s.encode_utf16().count() > 2000)
                        {
                            return (
                                Code::BAD_REQUEST,
                                Json(json!({"message":"Invalid Form Body","code":50035})),
                            );
                        }
                        status = m.patch.unwrap_or(Code::OK);
                        if status.is_success()
                            && let Some(id) = path.strip_prefix("/api/v10/channels/42/messages/")
                            && let Some(orig) = m.originals.iter_mut().find(|o| o["id"] == id)
                        {
                            for key in ["content", "embeds", "components", "flags"] {
                                if let Some(val) = body.get(key) {
                                    orig[key] = val.clone();
                                }
                            }
                        }
                        m.edits.push(body);
                    }
                    _ => panic!("unexpected request {uri}"),
                }
                if !status.is_success() {
                    let code = if status == Code::BAD_REQUEST { 50083 } else { 10008 };
                    return (status, Json(json!({"message":"edit failed","code":code})));
                }
                let mut posted = message();
                let id = 7 + m.sent.len() as u64;
                posted["id"] = json!(id.to_string());
                if m.sent.last().is_some_and(|card| card["embeds"][0]["title"] == "답변 확인")
                    && let Some(tx) = m.failure_card.take()
                {
                    let _ = tx.send((id, m.sent.last().unwrap().clone()));
                }
                (status, Json(posted))
            }
        },
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (http, addr.port(), server, mock)
}

async fn fixture_for(card: Value) -> Fixture {
    fixture_with_deadline(card, false).await
}

async fn fixture_with_deadline(card: Value, timed: bool) -> Fixture {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (http, port, server, mock) = mock_http().await;
    let channels = (ChannelId::new(42), ChannelId::new(41));
    let binding = ("relay", "claude");
    let until = timed.then(|| chrono::Utc::now() + chrono::Duration::seconds(2));
    let receipt = publish(&pool, &http, channels, binding, &card, (None, until))
        .await
        .unwrap();
    assert_eq!(receipt["message_ids"], json!(["8"]));
    let token = sqlx::query_scalar("SELECT card_token FROM discord_chat_cards")
        .fetch_one(&pool)
        .await
        .unwrap();
    Fixture {
        db,
        pool,
        http: Arc::new(http),
        cache: RuntimeHttpCache::default(),
        token,
        port,
        server,
        mock,
    }
}

#[test]
fn cards_post_for_mapped_channel_and_verified_thread_only() {
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
use crate::services::chat::state::test_rest;

                let mut config = crate::config::Config::default();
                config.agents = serde_yaml::from_str("[{id: relay, name: Relay, provider: claude, channels: {claude: '860301'}}]").unwrap();
                crate::config_live_reload::install(config);
                let f = fixture().await;
                let http = Arc::new(poise::serenity_prelude::HttpBuilder::new("card-fixture")
                    .proxy(format!("http://127.0.0.1:{}", f.port))
                    .ratelimiter_disabled(true)
                    .build());
                let _rest = test_rest::install(http);
                let registry = crate::services::chat::outbound::registry::new_registry();
                let shared = make_shared_data_for_tests_with_storage(Some(f.pool.clone()));
                shared.settings.write().await.allowed_channel_ids = vec![860301];
                registry.register("claude".into(), shared).await;
                let card = json!({"version":"1.0","createSurface":{"surfaceId":"report","catalogId":OPENUI,"components":[{"id":"root","component":"Header","text":"Summary"}]}});
                for id in [860301, 860302] {
                    let receipt = post(&registry, &f.pool, ChannelId::new(id), &card, None, None).await.unwrap();
                    assert_eq!(receipt["ok"], true, "{id}");
                }
                for id in [860303, 860304] {
                    assert!(matches!(post(&registry, &f.pool, ChannelId::new(id), &card, None, None).await, Err(PostError::Status(Code::FORBIDDEN))), "{id}");
                }
                let role = crate::domain::bot_role::UtilityBotRole::Notify;
                let (notify, _, server, sent) = mock_http().await;
                sent.lock().unwrap().sent.resize(100, Value::Null);
                bot_http::clients(&registry).set_utility_bot_http_for_tests(role, Arc::new(notify)).await;
                let interactive = sample().snapshot();
                let refused = post(&registry, &f.pool, ChannelId::new(860301), &interactive, Some("notify"), None).await;
                assert!(matches!(refused, Err(PostError::InteractiveBotMismatch)));
                let mut long = question();
                let nodes = long["createSurface"]["components"].as_array_mut().unwrap();
                nodes[0]["children"].as_array_mut().unwrap().push(json!("long"));
                nodes.push(json!({"id":"long","component":"Text","text":"가".repeat(4001)}));
                let refused = post(&registry, &f.pool, ChannelId::new(860301), &long, Some("notify"), None).await;
                assert!(matches!(refused, Err(PostError::InteractiveBotMismatch)));
                assert!(sent.lock().unwrap().sent_paths.is_empty());
                post(&registry, &f.pool, ChannelId::new(860301), &card, Some("notify"), None).await.unwrap();
                assert_eq!(sent.lock().unwrap().sent_paths, ["/api/v10/channels/860301/messages"]);
                server.abort();
                assert_eq!(f.mock.lock().unwrap().sent_paths, [
                    "/api/v10/channels/42/messages",
                    "/api/v10/channels/860301/messages",
                    "/api/v10/channels/860302/messages",
                ]);
                drop(registry);
                f.finish().await;
            });
    });
}

#[test]
fn only_own_bot_posts_in_a_verified_thread_can_be_deleted_pg() {
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
use crate::services::chat::state::test_rest;
            let mut config = crate::config::Config::default();
            config.agents = serde_yaml::from_str("[{id: relay, name: Relay, provider: claude, channels: {claude: '41'}}]").unwrap();
            crate::config_live_reload::install(config);
            let f = fixture().await;
            let _rest = test_rest::install(f.http.clone());
            let registry = crate::services::chat::outbound::registry::new_registry();
            let shared = make_shared_data_for_tests_with_storage(Some(f.pool.clone()));
            shared.settings.write().await.allowed_channel_ids = vec![41];
            registry.register("claude".into(), shared).await;
            let own = json!({"bot":true,"id":"99"});
            f.mock.lock().unwrap().originals = vec![
                json!({"id":"8","channel_id":"42","author":own}),
                json!({"id":"14","channel_id":"42","author":{"id":"71"}}),
                json!({"id":"10","channel_id":"42","author":{"bot":true,"id":"72"}}),
                json!({"id":"11","channel_id":"42","author":own,"components":[{"components":[{"custom_id":"allow"}]}]}),
                json!({"id":"12","channel_id":"42","author":own}),
            ];
            let delete = |channel, id| delete_owned_message(&registry, &f.pool, "relay", ChannelId::new(41), ChannelId::new(channel), MessageId::new(id));
            assert_eq!(delete(860302,12).await.unwrap_err().0, Code::FORBIDDEN);
            for (id, reason) in [(8,"awaiting_input"),(14,"human_message"),(10,"other_bot_message"),(11,"awaiting_input"),(13,"message_not_found")] {
                assert_eq!(delete(42,id).await.unwrap_err().1, reason);
            }
            delete(42,12).await.unwrap();
            let table = json!({"version":"1.0","createSurface":{"surfaceId":"report","catalogId":OPENUI,
                "components":[{"id":"root","component":"Table","headers":["물건","수량"],"rows":[["단추","17개"]]}]}});
            let start = chrono::Utc::now().timestamp_millis();
            let sent = publish(&f.pool,&f.http,(42.into(),41.into()),("relay","claude"),&table,(None,None)).await.unwrap();
            assert_eq!(sent["fallback"], false);
            let id = sent["message_ids"][0].as_str().unwrap();
            let components = f.mock.lock().unwrap().sent.last().unwrap()["components"].clone();
            f.mock.lock().unwrap().originals.push(json!({"id":id,"channel_id":"42","author":own,"components":components}));
            let scope = answer_scope(&f.pool, "claude");
            let turn = Some((start,chrono::Utc::now().timestamp_millis()+1));
            let raw = "재고\n\n| 물건 | 수량 |\n| --- | --- |\n| 단추 | 17개 |\n\n끝";
            assert_eq!(auto::display(Some(&scope),42,turn,raw).await.as_deref(),Some("재고\n\n끝"));
            delete(42,id.parse().unwrap()).await.unwrap();
            assert_eq!(f.mock.lock().unwrap().deleted, ["/api/v10/channels/42/messages/12".to_owned(),format!("/api/v10/channels/42/messages/{id}")]);
            drop(registry);
            f.finish().await;
        });
    });
}

fn app_cards_enabled() -> crate::config_live_reload::TestLiveGuard {
    let guard = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let mut config = crate::config::Config::default();
    config.mobile.cards = true;
    crate::config_live_reload::install(config);
    guard
}

#[tokio::test]
async fn owned_delete_follows_card_answerability_pg() {
    let _guard = app_cards_enabled();
    let ended = Some(chrono::Utc::now() - chrono::Duration::minutes(1));
    let kept = Err((Code::CONFLICT, "awaiting_input"));
    for (split, until, foreign, expected) in [
        (true, None, false, kept),
        (true, ended, false, Ok(())),
        (true, ended, true, Ok(())),
        (false, None, false, kept),
        (false, ended, false, Ok(())),
        (false, ended, true, Ok(())),
    ] {
        let f = fixture().await;
        let mut card = question();
        let nodes = card["createSurface"]["components"].as_array_mut().unwrap();
        nodes[0]["children"]
            .as_array_mut()
            .unwrap()
            .push(json!("form"));
        nodes.push(
            json!({"id":"form","component":"Modal","title":"의견","label":"입력",
            "fields":[{"id":"comment","label":"내용","value":"초안"}]}),
        );
        if split {
            nodes[0]["children"]
                .as_array_mut()
                .unwrap()
                .push(json!("long"));
            nodes.push(json!({"id":"long","component":"Text","text":"가".repeat(4001)}));
        }
        let start = f.mock.lock().unwrap().sent.len();
        let at = (ChannelId::new(42), ChannelId::new(41));
        let agent = ("relay", "claude");
        let posted = publish(&f.pool, &f.http, at, agent, &card, (None, until))
            .await
            .unwrap();
        assert_eq!(posted["fallback"], split);
        let ids = posted["message_ids"].as_array().unwrap();
        assert_eq!(ids.len() > 1, split);
        {
            let mut mock = f.mock.lock().unwrap();
            for (index, id) in ids.iter().enumerate() {
                let mut parts = vec![mock.sent[start + index]["components"].clone()];
                if foreign && index + 1 == ids.len() {
                    parts.push(json!([{"custom_id":"allow"}]));
                }
                mock.originals.push(json!({"id":id,"channel_id":"42",
                    "author":{"bot":true,"id":"99"},"components":parts}));
            }
        }
        let mut expected_deleted = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            let message = MessageId::new(id.as_str().unwrap().parse().unwrap());
            let deleted =
                super::owned_messages::delete_verified(&f.http, &f.pool, at.0, message).await;
            let expected = if foreign && index + 1 == ids.len() {
                kept
            } else {
                expected
            };
            assert_eq!(deleted, expected, "{split} {until:?} {foreign} {index}");
            if expected.is_ok() {
                expected_deleted.push(format!("/api/v10/channels/42/messages/{message}"));
            }
        }
        assert_eq!(f.mock.lock().unwrap().deleted, expected_deleted);
        f.finish().await;
    }
}

impl Fixture {
    fn click(&self, revision: i64, index: usize) -> ComponentInteraction {
        click(&self.token, revision, index)
    }
    async fn press(&self, rev: i64, index: usize) -> bool {
        accept(
            &self.pool,
            &self.click(rev, index),
            "claude",
            None,
            |id, agent| id == 41 && agent == "relay",
        )
        .await
        .unwrap()
        .is_some()
    }
    async fn recover(&self) -> Result<(), Error> {
        self.deliver().await.map(drop)
    }
    async fn deliver(&self) -> Result<bool, Error> {
        super::super::local_api::with_scoped_for_tests(
            self.port,
            Some(self.pool.clone()),
            resume(
                &self.pool,
                Some(&self.http),
                &self.token,
                &self.cache,
                |_| true,
            ),
        )
        .await
    }
    async fn pick(&self, revision: i64, index: usize, values: &[&str]) {
        let mut select = self.click(revision, index);
        select.data.kind = Kind::StringSelect {
            values: values.iter().map(|v| v.to_string()).collect(),
        };
        let accepted = accept(&self.pool, &select, "claude", None, |_, _| true).await;
        assert!(accepted.unwrap().is_some());
        self.recover().await.unwrap();
    }
    fn parts(&self) -> Vec<Value> {
        let mock = self.mock.lock().unwrap();
        let card = &mock.edits.last().unwrap()["components"][0];
        card["components"].as_array().unwrap().clone()
    }
    async fn check(&self, state: &str, displayed: i64, status: &str) {
        let actual: (String, i64, String) = sqlx::query_as(
            "SELECT delivery_state,displayed_revision,status FROM discord_chat_cards WHERE card_token=$1",
        )
        .bind(&self.token)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        assert_eq!(actual, (state.to_owned(), displayed, status.to_owned()));
    }
    async fn finish(self) {
        self.server.abort();
        self.pool.close().await;
        self.db.drop().await;
    }
}

#[derive(Clone, Default)]
struct CapturingWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturingWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturingWriter {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a2ui_openui_card_post_and_single_delivery() {
    let _guard = app_cards_enabled();
    let writer = CapturingWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(writer.clone())
        .with_env_filter(crate::logging::DEFAULT_TRACING_DIRECTIVE)
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing::subscriber::set_default(subscriber);
    let f = fixture().await;
    let body = f.mock.lock().unwrap().sent[0].clone();
    assert_eq!(body["flags"], 32768 | 4);
    assert_eq!(body["components"][0]["type"], 17);
    assert_eq!(body["components"][0]["accent_color"], 123);
    let parts = &body["components"][0]["components"];
    assert_eq!(parts[0]["content"], "## Title");
    assert_eq!(parts[3]["content"], "-# details");
    assert_eq!(parts[7]["type"], 9);
    assert_eq!(
        parts[7]["accessory"]["custom_id"],
        format!("a2c:{}:0:0", f.token)
    );
    let hidden = "fixture-card-body-not-for-log";
    let text = json!({"version":"1.0","createSurface":{"surfaceId":"report","catalogId":OPENUI,
        "components":[{"id":"root","component":"Text","text":hidden}]}});
    let text_receipt = publish(
        &f.pool,
        &f.http,
        (42.into(), 41.into()),
        ("relay", "claude"),
        &text,
        (None, None),
    )
    .await
    .unwrap();
    assert_eq!(text_receipt["fallback"], false);
    assert_eq!(text_receipt["message_ids"].as_array().unwrap().len(), 1);
    let mut envelope = sample().snapshot();
    envelope["createSurface"]["components"][1]["text"] = json!("한".repeat(4001));
    let receipt = publish(
        &f.pool,
        &f.http,
        (42.into(), 41.into()),
        ("relay", "claude"),
        &envelope,
        (None, None),
    )
    .await
    .unwrap();
    assert_eq!(receipt["fallback"], true);
    assert!(receipt["message_ids"].as_array().unwrap().len() >= 3);
    drop(subscriber);
    let log = String::from_utf8(writer.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<_> = log
        .lines()
        .filter(|line| line.contains("card posted"))
        .collect();
    assert_eq!(lines.len(), 3);
    let first_ids = json!(["8"]);
    for (line, (ids, fallback, controls)) in lines.into_iter().zip([
        (&first_ids, false, true),
        (&text_receipt["message_ids"], false, false),
        (&receipt["message_ids"], true, false),
    ]) {
        let ids: Vec<_> = ids
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap())
            .collect();
        assert!(line.contains(&format!("message_ids={ids:?}")));
        assert!(line.contains(&format!("fallback={fallback}")));
        assert!(line.contains(&format!("controls={controls}")));
        assert!(line.contains("channel=42") && line.contains("parent=41"));
    }
    assert!(!log.contains(hidden) && !log.contains(&f.token));
    for msg in &f.mock.lock().unwrap().sent[2..] {
        assert_eq!(msg["flags"], 4);
        let content = msg["content"].as_str().unwrap();
        assert!(
            content.starts_with("-# 📇 카드 텍스트 보기") && content.encode_utf16().count() <= 2000
        );
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM discord_chat_cards")
            .fetch_one(&f.pool)
            .await
            .unwrap(),
        3
    );
    let owned_elsewhere = DiscordBotSettings {
        owner_user_id: Some(2),
        ..Default::default()
    };
    let c = f.click(0, 1);
    assert!(
        accept(&f.pool, &c, "claude", None, |_, _| owned_elsewhere
            .allows_human_input(9))
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        accept(&f.pool, &c, "claude", None, |_, _| false)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!f.press(0, 99).await);
    let (a, b) = tokio::join!(f.press(0, 1), f.press(0, 2));
    assert_ne!(a, b);
    f.recover().await.unwrap();
    assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
    sqlx::query("UPDATE discord_chat_cards SET expires_at=now()")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(!f.press(1, 1).await);
    f.finish().await;
}

#[tokio::test]
async fn reusable_card_second_action_uses_new_revision() {
    let f = fixture().await;
    for idx in [1, 2] {
        let rev = idx as i64 - 1;
        assert!(f.press(rev, idx).await);
        f.recover().await.unwrap();
        assert!(!f.press(0, 1).await);
        let shown = json!(f.parts()).to_string();
        assert!(shown.contains(&format!("a2c:{}:{}:2", f.token, rev + 1)));
        let m = f.mock.lock().unwrap();
        assert_eq!(
            m.inputs[idx - 1]["origin_id"],
            format!("a2ui:{}:r{}:{idx}", f.token, rev + 1)
        );
    }
    f.mock.lock().unwrap().delivery = Some((Code::OK, json!({"delivery":"queued"})));
    f.pick(2, 3, &["Y"]).await;
    let shown = json!(f.parts()).to_string();
    assert!(shown.contains(&format!("a2c:{}:3:3", f.token)));
    assert!(shown.contains("\"default\":true"));
    let sent = f.mock.lock().unwrap().inputs[2]["text"].to_string();
    assert!(sent.contains("select"));
    f.finish().await;
}

#[cfg(unix)]
#[tokio::test]
async fn claude_continue_button_delivers_once_across_restart_pg() {
    use crate::services::chat::outbound::answer_port::GatewayPort;
    use crate::services::tui_o::writer::{DiscordPort, PostOutcome};
    use crate::services::turn_summary_line::{Footer, Outcome, render};
    let _guard = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let mut config = crate::config::Config::default();
    config.agents = serde_yaml::from_str(
        "[{id: relay, name: Relay, provider: claude, channels: {claude: '42'}}]",
    )
    .unwrap();
    crate::config_live_reload::install(config);
    let mut f = fixture().await;
    let port = GatewayPort::new(f.http.clone(), 99);
    let notice = render(Outcome::ModelUnavailable, Footer::default());
    let PostOutcome::Created(post) = port
        .post_origin_reply(
            42,
            notice,
            None,
            None,
            None,
            (false, Some("모델 확인"), None),
        )
        .await
    else {
        panic!("footer was not delivered")
    };
    let sent = f.mock.lock().unwrap().sent.last().unwrap().clone();
    assert!(
        sent["embeds"][0]["description"]
            .as_str()
            .unwrap()
            .contains("/model")
    );
    assert_eq!(sent["embeds"][0]["title"], "모델 확인");
    let buttons = sent["components"][0]["components"].as_array().unwrap();
    assert_eq!(buttons.len(), 1);
    assert_eq!(buttons[0]["label"], "이어서 하기");
    let mut button = f.click(0, 0);
    button.message.id = post.id.into();
    button.data.custom_id = buttons[0]["custom_id"].as_str().unwrap().into();
    let enabled = |id, agent: &str| id == 42 && agent == "relay";
    let press = async |pool: &PgPool| {
        accept(pool, &button, "claude", None, enabled)
            .await
            .unwrap()
    };
    let (a, b) = tokio::join!(press(&f.pool), press(&f.pool));
    assert_ne!(a.is_some(), b.is_some());
    f.token = a.or(b).unwrap();
    f.pool.close().await;
    f.pool = f.db.connect_and_migrate().await;
    f.recover().await.unwrap();
    assert!(press(&f.pool).await.is_none());
    f.recover().await.unwrap();
    let inputs = f.mock.lock().unwrap().inputs.clone();
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0]["text"], "이어서 진행해 주세요.");

    use crate::services::chat::actions::stop::{NO_ACTIVE_TURN_RESPONSE, command_text};
    use crate::services::chat::stop::begin_user_stop;
    use crate::services::provider::CancelToken;
    use crate::services::provider_auth_profile::ProviderAuthOverlay;
    use crate::services::turn_summary_line::quota::record_launch;
    use adk_runtime::services::cswap::CswapService;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let cswap = dir.path().join("cswap");
    let (list, reads) = (cswap.with_extension("json"), cswap.with_extension("reads"));
    std::fs::write(
        &cswap,
        "#!/bin/sh\ncat \"$0.json\" && echo read >> \"$0.reads\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&cswap, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _cswap = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CSWAP_PATH",
        &cswap,
    );
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        dir.path(),
    );
    let login = |number: Option<u64>| {
        let now = chrono::Utc::now();
        let reset = (now + chrono::Duration::hours(5)).to_rfc3339();
        let usage = json!({"fiveHour":{"pct":15,"resetsAt":reset}});
        let row = json!({"number":number,"active":true,"usageStatus":"ok",
            "usageFetchedAt":now.to_rfc3339(),"usage":usage});
        let body = number.map(|_| json!({"activeAccountNumber":number,"accounts":[row]}));
        std::fs::write(
            &list,
            body.map_or_else(String::new, |body| body.to_string()),
        )
        .unwrap();
    };
    let launch = async |number| {
        login(number);
        let _ = std::fs::remove_file(&reads);
        record_launch(
            Some(42),
            ProviderAuthOverlay::default_for(ProviderKind::Claude),
        )
        .unwrap();
        for _ in 0..500 {
            if reads.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    login(Some(1));
    CswapService::global()
        .list_accounts("fixture".into(), None)
        .await
        .unwrap();
    let shared = super::super::discord_fixture::make_shared_data_for_tests_with_storage(Some(
        f.pool.clone(),
    ));
    f.cache.claude_turns = shared.http.claude_turns.clone();
    let mut port = port;
    port.runtime = Arc::downgrade(&shared);
    let channel = ChannelId::new(42);
    let input = 1_350_000_000_000_001_234;
    let turn = ClaudeTurn {
        shared: Arc::downgrade(&shared),
        input,
        user: 200,
        cancel: Arc::new(CancelToken::new()),
        model: Some("sonnet".into()),
        session: "first".into(),
    };
    let failed = async |id| {
        let notice = render(Outcome::ModelUnavailable, Footer::default());
        let outcome = port
            .post_origin_reply(
                42,
                notice,
                None,
                None,
                None,
                (false, Some("모델 확인"), Some(id)),
            )
            .await;
        let PostOutcome::Created(post) = outcome else {
            panic!("missing model notice")
        };
        post.id
    };
    let stop = async || {
        command_text(&begin_user_stop(&shared, &ProviderKind::Claude, channel, "!stop", 7).await)
    };
    launch(Some(1)).await;
    login(Some(2));
    shared.http.claude_turns.insert(channel, turn.clone());
    let first = failed(input).await;
    f.token = continuation_token(first);
    turn.cancel.mark_completion_cleanup();
    turn.cancel.cancelled.store(true, Ordering::Release);
    button.message.id = first.into();
    assert!(
        accept(&f.pool, &button, "claude", None, enabled)
            .await
            .unwrap()
            .is_none()
    );
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    f.mock.lock().unwrap().hold = Some((entered.clone(), release.clone()));
    let accepted = async {
        entered.notified().await;
        let body: Value = sqlx::query_scalar(
            "SELECT pending_payload FROM discord_chat_cards WHERE card_token=$1",
        )
        .bind(&f.token)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        let claimed = cards::claim_pending(&f.pool, "", &body).await;
        let stopped = stop().await;
        release.notify_one();
        assert!(claimed);
        assert_eq!(stopped, NO_ACTIVE_TURN_RESPONSE);
    };
    let (resumed, ()) = await_within(async { tokio::join!(f.recover(), accepted) }, WAIT_CAP).await;
    resumed.unwrap();
    f.recover().await.unwrap();
    let closed: bool = sqlx::query_scalar(
        "SELECT status='closed' AND delivery_state='confirmed' FROM discord_chat_cards WHERE card_token=$1",
    )
    .bind(&f.token)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(closed);
    shared.http.claude_turns.insert(channel, turn.clone());
    {
        let m = f.mock.lock().unwrap();
        assert_eq!(m.inputs.len(), 2);
        assert_eq!(m.inputs[1]["text"], "이어서 진행해 주세요.");
        assert_eq!(m.inputs[1]["author_discord_user_id"], "200");
        assert_eq!(m.inputs[1]["channel_id"], "42");
        assert_eq!(m.inputs[1]["origin_id"], format!("a2ui:{}:r1:0", f.token));
        let edit = m.edits.last().unwrap();
        assert_eq!(edit["content"], "계정이 바뀌어 자동으로 이어 가요");
        assert_eq!(edit["embeds"], json!([]));
        assert_eq!(edit["components"], json!([]));
    }
    let first_token = f.token.clone();
    let second = failed(input).await;
    f.token = continuation_token(second);
    f.recover().await.unwrap();
    assert_eq!(f.mock.lock().unwrap().inputs.len(), 2);
    assert_eq!(
        f.mock.lock().unwrap().sent.last().unwrap()["components"][0]["components"][0]["label"],
        "이어서 하기"
    );
    f.token = first_token;
    let origins = [format!("a2ui:{}:r1:0", f.token)];
    let receipt = crate::db::turns::TurnReceipt {
        turn_id: "discord:42:9876543",
        channel_id: "42",
        agent_id: None,
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &origins,
        outcome: crate::db::turns::TerminalOutcome::Cancelled,
        confirmed_at: chrono::Utc::now(),
    };
    crate::services::queue::cancel_effects::commit_drop_for_test(&f.pool, &receipt)
        .await
        .unwrap();
    f.recover().await.unwrap();
    {
        let mock = f.mock.lock().unwrap();
        let edit = mock.edits.last().unwrap();
        assert_eq!(edit["content"], "");
        assert_eq!(edit["embeds"], mock.sent.last().unwrap()["embeds"]);
        let button = &edit["components"][0]["components"][0];
        assert_eq!(button["label"], "이어서 하기");
        assert_ne!(button["disabled"], true);
        assert_eq!(mock.inputs.len(), 2);
    }
    f.token = continuation_token(second);
    button.message.id = second.into();
    assert!(
        accept(&f.pool, &button, "claude", None, enabled)
            .await
            .unwrap()
            .is_some()
    );
    f.recover().await.unwrap();
    assert_eq!(f.mock.lock().unwrap().inputs.len(), 3);

    for case in [
        "same", "unread", "invalid", "ended", "next", "stop", "restart",
    ] {
        launch(Some(if case == "same" { 2 } else { 1 })).await;
        login((case != "unread").then_some(2));
        let mut candidate = ClaudeTurn {
            session: case.into(),
            cancel: Arc::new(CancelToken::new()),
            ..turn.clone()
        };
        if case == "invalid" {
            candidate.model = Some("no-such-claude-model".into());
        }
        shared.http.claude_turns.insert(channel, candidate);
        if case == "ended" {
            assert_eq!(stop().await, NO_ACTIVE_TURN_RESPONSE);
        }
        let post = failed(input).await;
        f.token = continuation_token(post);
        match case {
            "next" => {
                shared.last_message_ids.insert(channel, input + 1);
            }
            "stop" => {
                assert_eq!(stop().await, "이어가지 않을게요.");
                assert_eq!(stop().await, NO_ACTIVE_TURN_RESPONSE);
            }
            "restart" => {
                shared.http.claude_turns.remove(&channel);
            }
            _ => {}
        }
        f.recover().await.unwrap();
        shared.last_message_ids.remove(&channel);
        let m = f.mock.lock().unwrap();
        assert_eq!(m.inputs.len(), 3, "{case}");
        let card = if matches!(case, "next" | "stop" | "restart") {
            m.edits.last()
        } else {
            m.sent.last()
        }
        .unwrap();
        let live = &card["components"][0]["components"][0];
        assert_eq!(live["label"], "이어서 하기", "{case}");
        assert_ne!(live["disabled"], true, "{case}");
    }
    shared.http.claude_turns.insert(
        channel,
        ClaudeTurn {
            session: "unknown".into(),
            ..turn
        },
    );
    launch(None).await;
    login(Some(2));
    for _ in 0..2 {
        let post = failed(input).await;
        f.token = continuation_token(post);
        f.recover().await.unwrap();
        assert_eq!(f.mock.lock().unwrap().inputs.len(), 3);
    }
    shared.http.claude_turns.remove(&channel);
    f.finish().await;
}

#[cfg(unix)]
async fn failed_codex_input(f: &Fixture, message: u64, codex_target: Value) -> (u64, Value) {
    use crate::services::chat::finish::test_support::native_turn::*;
    use crate::services::chat::outbound::answer_port::GatewayPort;
    use crate::services::tui_o::{
        ownership::OwnershipGate,
        shadow::ShadowProvider,
        writer::host::test_io::{Alarms, AnyLease},
    };
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        &root,
    );
    let shared = receipt_boot(&f.pool, &root, ProviderKind::Codex, 1, 42).await;
    let path = root.join("runtime/input.json");
    let (input, ..) = effect_fixture_at(&shared, &path, 42, message, true, codex_target).await;
    b2b_active(&input, &shared).await;
    let capture = SupplyCapture::new(&input, &root.join("writer"), true);
    drop(capture.writer);
    let store = &capture._store;
    let era = store.read_era().unwrap().unwrap();
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let writer = SupplyWriter::<GatewayPort>::new(
        store.open_channel(&era, 42).unwrap().unwrap(),
        gate,
        Arc::new(GatewayPort::new(f.http.clone(), 99)),
        AnyLease,
        Alarms::default(),
    );
    let (tx, card) = tokio::sync::oneshot::channel();
    f.mock.lock().unwrap().failure_card = Some(tx);
    let finish = serve_writer(42, &shared, ShadowProvider::Codex, writer, capture.bindings);
    let source = input.ticket.source.as_ref().unwrap();
    let mut file = std::fs::File::create(&source.transcript).unwrap();
    codex_prompt(&mut file, &source.session_id, 1_796_439_600_250);
    let mut end = codex_event("task_complete", "one");
    end["payload"]["error"] = json!({"message":"server error"});
    writeln!(file, "{end}").unwrap();
    let card = await_within(card, WAIT_CAP).await;
    finish().await;
    card.unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn expired_and_failed_notices_resend_each_surviving_input_once_after_restart_pg() {
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::finish::test_support::native_turn::receipt_target;
    use crate::services::chat::{http, outbound::answer_port::GatewayPort};
    use crate::services::tui_o::writer::{DiscordPort, PostOutcome};
    use poise::serenity_prelude::Permissions;
    let _guard = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let mut config = crate::config::Config::default();
    config.agents = serde_yaml::from_str(
        "[{id: relay, name: Relay, provider: claude, channels: {claude: '41'}}]",
    )
    .unwrap();
    crate::config_live_reload::install(config);
    let mut f = fixture().await;
    let codex_target = {
        let mut codex = make_shared_data_for_tests_with_storage(Some(f.pool.clone()));
        Arc::get_mut(&mut codex).unwrap().provider = ProviderKind::Codex;
        receipt_target(&codex, std::path::Path::new("/adk/hosted.sock"), 42).await
    };
    let mut notices = Vec::new();
    for (index, text) in ["expired", "failed", "deleted", "bot"]
        .into_iter()
        .enumerate()
    {
        let id = 940_000_000_037_583 + index as u64;
        let mut original = message();
        original["id"] = json!(id.to_string());
        original["content"] = json!(text);
        original["author"]["id"] = json!("9");
        original["author"]["bot"] = json!(text == "bot");
        if text == "expired" {
            let mut quote = message();
            quote["id"] = json!("456");
            quote["content"] = json!("인용한 글");
            original["type"] = json!(19);
            original["message_reference"] = json!({"channel_id":"42","message_id":"456"});
            original["referenced_message"] = quote;
        } else if text == "failed" {
            original["content"] = json!("");
            original["message_snapshots"] = json!([{"message": {
                "type":0,"timestamp":original["timestamp"],"content":text,"mentions":[],
                "attachments":[],"embeds":[]
            }}]);
        }
        f.mock.lock().unwrap().originals.push(original.clone());
        let (posted, sent) = if text == "expired" {
            let source = serde_json::from_value(original).unwrap();
            let id = http::send_notice(
                &f.http,
                ChannelId::new(42),
                "하루가 지났어요.",
                "입력 만료",
                Some(&source),
            )
            .await
            .unwrap()
            .id
            .get();
            (id, f.mock.lock().unwrap().sent.last().unwrap().clone())
        } else {
            failed_codex_input(&f, id, codex_target.clone()).await
        };
        assert_eq!(sent["message_reference"]["message_id"], id.to_string());
        if text == "bot" {
            assert!(buttons(&sent).is_empty(), "{sent}");
            assert!(!sent.to_string().contains("두 번 실행"), "{sent}");
            continue;
        }
        assert_eq!(buttons(&sent).len(), 1, "{text}: {sent}");
        if text == "deleted" {
            f.mock.lock().unwrap().originals.pop();
        }
        if text != "expired" {
            assert!(
                sent["embeds"][0]["fields"]
                    .to_string()
                    .contains("두 번 실행")
            );
        }
        notices.push((posted, sent, text));
    }
    let post = GatewayPort::new(f.http.clone(), 99)
        .post_origin_reply(
            42,
            "안전 검토".into(),
            None,
            Some(940_000_000_037_584),
            None,
            (true, Some("답변 확인"), None),
        )
        .await;
    assert!(matches!(post, PostOutcome::Created(_)));
    let plain = f.mock.lock().unwrap().sent.last().unwrap().clone();
    assert_eq!(plain["message_reference"]["message_id"], "940000000037584");
    assert_eq!(plain["embeds"][0]["title"], "답변 확인");
    assert!(!plain.to_string().contains("두 번 실행"));
    assert!(plain["components"].as_array().is_none_or(Vec::is_empty));
    f.pool.close().await;
    f.pool = f.db.connect_and_migrate().await;
    let shared = make_shared_data_for_tests_with_storage(Some(f.pool.clone()));
    shared.settings.write().await.owner_user_id = Some(9);
    shared.settings.write().await.allowed_user_ids = vec![10];
    let data = Data {
        shared,
        token: String::new(),
        provider: ProviderKind::Claude,
    };
    let _rest = crate::services::chat::state::test_rest::install(f.http.clone());
    for (posted, sent, text) in notices {
        let mut click = f.click(0, 0);
        click.message.id = posted.into();
        click.channel = Some(
            serde_json::from_value(json!({"id":"42","type":11,"parent_id":"41","name":"thread"}))
                .unwrap(),
        );
        let choices = buttons(&sent);
        assert_eq!(choices.len(), 1, "{sent}");
        assert_eq!(choices[0].0, "다시 보내기");
        click.data.custom_id = choices[0].1.clone();
        let scope = async {
            let press = async |i: &ComponentInteraction| select(&f.http, i, &data).await;
            click.member.get_or_insert_default().permissions = Some(Permissions::SEND_MESSAGES);
            assert!(
                press(&click)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("권한")
            );
            click.member.as_mut().unwrap().permissions =
                Some(Permissions::SEND_MESSAGES_IN_THREADS);
            let mut other = click.clone();
            other.user.id = 10.into();
            let (one, two) = tokio::join!(press(&click), press(&other));
            if text == "deleted" {
                for attempt in [one, two] {
                    assert!(attempt.unwrap_err().to_string().contains("삭제"));
                }
            } else {
                assert_ne!(one.unwrap(), two.unwrap());
                let edit = f.mock.lock().unwrap().edits.last().unwrap().clone();
                assert!(edit.get("embeds").is_none() && edit.get("content").is_none());
                assert_eq!(buttons(&edit)[0].0, "보냄");
            }
            assert!(!matches!(press(&click).await, Ok(true)));
            sqlx::query("UPDATE discord_chat_cards SET expires_at=now()-interval '1 day' WHERE card_message_id=$1")
                .bind(posted as i64).execute(&f.pool).await.unwrap();
            if text == "deleted" {
                assert!(
                    press(&click)
                        .await
                        .unwrap_err()
                        .to_string()
                        .contains("삭제")
                );
            } else {
                assert!(!matches!(press(&click).await, Ok(true)));
            }
        };
        super::super::local_api::with_scoped_for_tests(f.port, Some(f.pool.clone()), scope).await;
    }
    let inputs = f.mock.lock().unwrap().inputs.clone();
    assert_eq!(inputs.len(), 2);
    for input in &inputs {
        let origin = input["origin_id"].as_str().unwrap();
        assert!(origin.starts_with("a2ui-retained:"), "{origin}");
    }
    let expired = inputs[0]["text"].as_str().unwrap();
    assert!(
        expired.contains("인용한 글") && expired.ends_with("expired"),
        "{expired}"
    );
    assert_eq!(inputs[1]["text"], "[전달한 글]\n> failed");
    drop(data);
    f.finish().await;
}

#[cfg(unix)]
#[tokio::test]
async fn only_one_allowed_writer_can_resend_the_original_in_its_thread_after_restart_pg() {
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::state::test_rest;
    use poise::serenity_prelude::Permissions;
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _guard = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let mut config = crate::config::Config::default();
    config.agents = serde_yaml::from_str(
        "[{id: relay, name: Relay, provider: claude, channels: {claude: '41'}}]",
    )
    .unwrap();
    crate::config_live_reload::install(config);
    let mut f = fixture().await;
    let _rest = test_rest::install(f.http.clone());
    let shared = make_shared_data_for_tests_with_storage(Some(f.pool.clone()));
    let message = 940_000_000_037_583_u64;
    let channel = ChannelId::new(42);
    let directory = crate::services::chat::settings::channel_upload_dir(channel).unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("sample.txt");
    std::fs::write(&path, "hello").unwrap();
    let file = format!("[File uploaded] sample.txt → {} (5 bytes)", path.display());
    let original = |text: &str, id: u64| -> crate::services::turn_orchestrator::PendingQueueItem {
        serde_json::from_value(json!({
            "channel_id":42,"message_id":id,"author_id":7,"text":text,
            "pending_uploads":[file],"reply_context":"reply to 456"
        }))
        .unwrap()
    };
    let text = "첫 줄 @everyone https://example.org ||숨긴 글||";
    for _ in 0..2 {
        shared
            .unanswered_input_notice(channel, message, Some(original(text, message)), false)
            .await
            .unwrap();
    }
    shared
        .unanswered_input_notice(channel, message + 1, Some(original("", message + 1)), false)
        .await
        .unwrap();
    let mut bot = original("명령봇의 글", message + 2);
    bot.author_is_bot = true;
    shared
        .unanswered_input_notice(channel, message + 2, Some(bot), false)
        .await
        .unwrap();
    let ids = [message + 3, message + 4];
    let mut group = original("first question\nsecond question", ids[0]);
    group.source_message_ids = ids.to_vec();
    for id in ids {
        shared
            .unanswered_input_notice(channel, id, Some(group.clone()), false)
            .await
            .unwrap();
    }
    let joined = message + 5;
    let mut post = fixtures::message();
    post["id"] = json!(joined.to_string());
    post["author"]["id"] = json!("10");
    post["content"] = json!("진행 중에 합류한 글");
    f.mock.lock().unwrap().originals.push(post);
    shared
        .unanswered_input_notice(channel, joined, None, false)
        .await
        .unwrap();
    let posts = f.mock.lock().unwrap().sent.clone();
    assert_eq!(posts.len(), 7);
    assert_eq!(buttons(&posts[6]).len(), 1);
    for (index, own, other) in [
        (4, "first question", "second question"),
        (5, "second question", "first question"),
    ] {
        let notice = posts[index].to_string();
        assert!(
            notice.contains(own) && !notice.contains(other) && buttons(&posts[index]).is_empty()
        );
    }
    let shown = posts[1].to_string();
    assert!(shown.contains("24시간"));
    assert!(shown.contains("첫 줄") && shown.contains("<https://example.org>"));
    assert_eq!(posts[1]["allowed_mentions"]["replied_user"], false);
    assert!(
        shown.contains("이미 시작한 일이 두 번 실행될 수 있어요")
            && shown.contains("자동으로 다시 보내지 않아요")
    );
    assert!(
        !shown.contains("@everyone")
            && !shown.contains("숨긴 글")
            && !shown.contains("reply to 456")
    );
    assert!(posts[2].to_string().contains("첨부") && buttons(&posts[2]).len() == 1);
    assert!(posts[3].to_string().contains("명령봇의 글") && buttons(&posts[3]).is_empty());
    assert!(
        posts[3]
            .to_string()
            .contains(&format!("/12/42/{}", message + 2))
    );
    assert!(buttons(&posts[3]).is_empty());
    assert!(f.mock.lock().unwrap().inputs.is_empty());
    drop(shared);
    f.pool.close().await;
    f.pool = f.db.connect_and_migrate().await;
    f.mock.lock().unwrap().attachment_pool = Some(f.pool.clone());
    let shared = make_shared_data_for_tests_with_storage(Some(f.pool.clone()));
    shared.settings.write().await.owner_user_id = Some(9);
    shared.settings.write().await.allowed_user_ids = vec![10];
    let data = Data {
        shared,
        token: String::new(),
        provider: ProviderKind::Claude,
    };
    let mut click = f.click(0, 0);
    click.message.id = 9.into();
    click.data.custom_id = buttons(&posts[1])[0].1.clone();
    let scope = async {
        let send = Permissions::SEND_MESSAGES_IN_THREADS;
        let press = async |i: &ComponentInteraction| select(&f.http, i, &data).await.unwrap();
        for (id, bot, permission) in [
            (11_u64, false, send),
            (9, true, send),
            (9, false, Permissions::SEND_MESSAGES),
        ] {
            let mut denied = click.clone();
            denied.user.id = id.into();
            denied.user.bot = bot;
            denied.member.get_or_insert_default().permissions = Some(permission);
            assert!(!press(&denied).await);
        }
        click.member.get_or_insert_default().permissions = Some(send);
        let mut other = click.clone();
        other.user.id = 10.into();
        let (one, two) = tokio::join!(press(&click), press(&other));
        assert_ne!(one, two);
        assert!(!press(&click).await);
    };
    let scoped =
        super::super::local_api::with_scoped_for_tests(f.port, Some(f.pool.clone()), scope);
    await_within(scoped, WAIT_CAP).await;
    let sent = f.mock.lock().unwrap().inputs.clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["channel_id"], "42");
    assert_eq!(sent[0]["text"], format!("{file}\n\nreply to 456\n\n{text}"));
    let done = f.mock.lock().unwrap().edits.last().unwrap().clone();
    assert!(done.to_string().contains("다시 보냈어요") && buttons(&done).is_empty());
    crate::services::chat::settings::cleanup_channel_uploads(channel);
    click.message.id = 10.into();
    click.data.custom_id = buttons(&posts[2])[0].1.clone();
    let missing = select(&f.http, &click, &data);
    let scoped =
        super::super::local_api::with_scoped_for_tests(f.port, Some(f.pool.clone()), missing);
    assert!(!await_within(scoped, WAIT_CAP).await.unwrap());
    let refused = f.mock.lock().unwrap().edits.last().unwrap().to_string();
    assert!(refused.contains("원래 글에서 다시 보내") && !refused.contains("다시 보냈어요"));
    assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
    click.message.id = 14.into();
    click.data.custom_id = buttons(&posts[6])[0].1.clone();
    let scope = async {
        assert!(select(&f.http, &click, &data).await.unwrap());
        assert!(!select(&f.http, &click, &data).await.unwrap());
    };
    super::super::local_api::with_scoped_for_tests(f.port, Some(f.pool.clone()), scope).await;
    let sent = f.mock.lock().unwrap().inputs.clone();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1]["text"], "진행 중에 합류한 글");
    assert_eq!(sent[1]["author_discord_user_id"], "9");
    drop(data);
    f.finish().await;
}

#[tokio::test]
async fn card_restart_after_cas_before_http_pg() {
    let mut f = fixture().await;
    assert!(f.press(0, 0).await);
    f.pool.close().await;
    f.pool = f.db.connect_and_migrate().await;
    for (code, error) in [
        (Code::SERVICE_UNAVAILABLE, "worker_node_missing"),
        (Code::ACCEPTED, "admission_pending"),
    ] {
        f.mock.lock().unwrap().delivery = Some((code, json!({"ok":false,"error":error})));
        assert!(f.recover().await.is_err());
        f.check("pending", 0, "active").await;
    }
    f.mock.lock().unwrap().delivery = Some((Code::OK, json!({"delivery":"injected"})));
    f.recover().await.unwrap();
    f.check("confirmed", 1, "closed").await;
    {
        let m = f.mock.lock().unwrap();
        assert!(m.inputs.iter().all(|input| input == &m.inputs[0]));
        assert_eq!(m.inputs[0]["channel_id"], "42");
        let parts = &m.edits.last().unwrap()["components"][0]["components"];
        assert_eq!(parts[7]["accessory"]["disabled"], true);
        assert_eq!(parts[9]["components"][0]["disabled"], true);
        assert_eq!(parts[11]["components"][0]["disabled"], true);
    }
    assert!(!f.press(1, 1).await);
    f.finish().await;
}

#[tokio::test]
async fn card_unknown_does_not_mint_new_origin_pg() {
    for response in [
        json!({"delivery":"unconfirmed"}),
        json!({"error":"admission_unknown"}),
    ] {
        let f = fixture().await;
        assert!(f.press(0, 1).await);
        f.mock.lock().unwrap().delivery = Some((Code::ACCEPTED, response));
        assert!(f.recover().await.is_err());
        f.check("unknown", 1, "active").await;
        f.recover().await.unwrap();
        assert!(!f.press(1, 2).await);
        assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
        let parts = f.parts();
        let line = &parts.last().unwrap()["content"];
        assert_eq!(line, "전달 여부 미확인 · A");
        assert_eq!(parts[9]["components"][0]["disabled"], true);
        f.finish().await;
    }
}

fn question() -> Value {
    json!({"version":"1.0","createSurface":{"surfaceId":"ask","catalogId":OPENUI,"dataModel":{"chosen":[]},
        "components":[{"id":"root","component":"Card","children":["pick","send"]},
            {"id":"pick","component":"Select","variant":"multipleSelection","submitOnSelect":false,
                "value":{"@path":"/chosen"},"options":[{"label":"고를 것이 있을 때","value":"v-choice"},
                {"label":"숫자 비교와 추이","value":"v-trend"},{"label":"늘","value":"v-always"}]},
            {"id":"send","component":"Button","child":"label","action":{"event":{"name":"send"}}},
            {"id":"label","component":"Text","text":"보내기"}]}})
}

#[tokio::test]
async fn default_card_closes_after_one_delivery_and_names_the_choice_pg() {
    let f = fixture_for(question()).await;
    f.pick(0, 0, &["v-choice", "v-trend"]).await;
    f.check("idle", 1, "active").await;
    assert!(f.press(1, 1).await);
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    f.mock.lock().unwrap().hold = Some((entered.clone(), release.clone()));
    let waiting = async {
        entered.notified().await;
        while f.mock.lock().unwrap().edits.len() < 2 {
            tokio::task::yield_now().await;
        }
        let parts = f.parts();
        assert_eq!(parts[1]["components"][0]["label"], "보내는 중");
        assert_eq!(parts[1]["components"][0]["disabled"], true);
        assert!(!f.press(1, 1).await && !f.press(2, 1).await);
        release.notify_one();
    };
    let (sent, ()) = await_within(async { tokio::join!(f.deliver(), waiting) }, WAIT_CAP).await;
    assert!(sent.unwrap());
    f.check("confirmed", 2, "closed").await;
    assert!(!f.press(2, 1).await);
    assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
    let parts = f.parts();
    assert_eq!(parts[0]["components"][0]["disabled"], true);
    assert_eq!(parts[1]["components"][0]["label"], "보냄");
    assert_eq!(parts[1]["components"][0]["disabled"], true);
    let line = "보냄 · 고를 것이 있을 때, 숫자 비교와 추이";
    assert_eq!(parts[2]["content"], line);
    assert_eq!(f.mock.lock().unwrap().sent.len(), 1);
    f.finish().await;
}

#[tokio::test]
async fn card_posted_before_the_default_stays_reusable_pg() {
    let f = fixture_for(question()).await;
    sqlx::query("UPDATE discord_chat_cards SET snapshot=$1")
        .bind(Surface::publication(&question()).unwrap().snapshot())
        .execute(&f.pool)
        .await
        .unwrap();
    for revision in 0..2 {
        assert!(f.press(revision, 1).await);
        assert!(f.deliver().await.unwrap());
        f.check("confirmed", revision + 1, "active").await;
    }
    assert_eq!(f.mock.lock().unwrap().inputs.len(), 2);
    f.finish().await;
}

#[tokio::test]
async fn refused_card_is_revived_only_when_input_was_never_admitted_pg() {
    use crate::db::imsg_reply::{AdmissionIdentity, reserve_admission_for_source};
    for (admitted, expired) in [(false, false), (true, false), (false, true)] {
        let f = fixture_with_deadline(question(), expired).await;
        assert!(f.press(0, 1).await);
        if expired {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        let origin = format!("a2ui:{}:r1:1", f.token);
        if admitted {
            let identity = AdmissionIdentity {
                origin_id: &origin,
                agent_id: "relay",
                channel_id: "42",
                person_id: 9,
                request_hash: "v2:card",
            };
            let reserved = reserve_admission_for_source(&f.pool, &identity, "external").await;
            assert!(reserved.unwrap());
        }
        f.mock.lock().unwrap().delivery = Some((
            Code::FORBIDDEN,
            json!({"ok":false,"error":"author_not_allowed"}),
        ));
        let outcome = f.deliver().await;
        let button = f.parts()[1]["components"][0].clone();
        let line = f.parts()[2]["content"].clone();
        f.mock.lock().unwrap().delivery = None;
        if admitted {
            assert!(outcome.is_err());
            f.check("unknown", 1, "active").await;
            assert_eq!(button["disabled"], true);
            assert_eq!(line, "전달 여부 미확인 · 보내기");
            assert!(!f.press(1, 1).await);
        } else {
            assert!(!outcome.unwrap());
            assert_eq!(line, "보내지 못함: 여기에 글을 보낼 권한이 없어요.");
            if expired {
                f.check("idle", 1, "closed").await;
                assert!(!f.press(1, 1).await);
                f.finish().await;
                continue;
            }
            f.check("idle", 1, "active").await;
            assert!(button.get("disabled").is_none());
            assert_eq!(button["label"], "보내기");
            assert!(f.press(1, 1).await);
            assert!(f.deliver().await.unwrap());
            f.check("confirmed", 2, "closed").await;
        }
        f.finish().await;
    }
}

#[tokio::test]
async fn recovery_during_inflight_delivery_keeps_click_confirmed_pg() {
    for (code, replay) in [
        (
            Code::ACCEPTED,
            json!({"ok":false,"error":"admission_pending"}),
        ),
        (Code::OK, json!({"delivery":"started"})),
    ] {
        let f = fixture().await;
        assert!(f.press(0, 1).await);
        let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        {
            let mut m = f.mock.lock().unwrap();
            m.delivery = Some((code, replay));
            m.hold = Some((entered.clone(), release.clone()));
        }
        let overlap = async {
            entered.notified().await;
            let _ = f.recover().await;
            release.notify_one();
        };
        let (click, ()) =
            await_within(async { tokio::join!(f.recover(), overlap) }, WAIT_CAP).await;
        assert!(click.is_ok(), "delivered click reported failure: {click:?}");
        f.recover().await.unwrap();
        f.check("confirmed", 1, "active").await;
        f.finish().await;
    }
}

#[tokio::test]
async fn confirmed_card_edit_retries_without_redelivery_pg() {
    for code in [
        Code::OK,
        Code::FORBIDDEN,
        Code::NOT_FOUND,
        Code::BAD_REQUEST,
    ] {
        let f = fixture().await;
        assert!(f.press(0, 1).await);
        f.mock.lock().unwrap().patch = Some(Code::INTERNAL_SERVER_ERROR);
        f.recover().await.unwrap();
        f.check("confirmed", 0, "active").await;
        f.mock.lock().unwrap().patch = Some(code);
        f.recover().await.unwrap();
        let edits = f.mock.lock().unwrap().edits.len();
        f.recover().await.unwrap();
        if code == Code::BAD_REQUEST {
            f.check("confirmed", 0, "active").await;
        } else if code == Code::NOT_FOUND {
            f.check("confirmed", 1, "closed").await;
        } else {
            f.check("confirmed", 1, "active").await;
        }
        assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
        assert_eq!(f.mock.lock().unwrap().edits.len(), edits);
        if code == Code::BAD_REQUEST {
            f.mock.lock().unwrap().patch = None;
            pg_wakeup::thread_opened(&f.pool, 42).await;
            f.recover().await.unwrap();
            f.check("confirmed", 1, "active").await;
            assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
            assert!(f.press(1, 1).await);
        }
        f.finish().await;
    }
}

#[tokio::test]
async fn delivered_card_takes_the_next_answer_while_discord_refuses_edits_pg() {
    for (code, displayed) in [
        (Code::INTERNAL_SERVER_ERROR, [0, 0]),
        (Code::FORBIDDEN, [1, 2]),
    ] {
        let f = fixture().await;
        f.mock.lock().unwrap().patch = Some(code);
        for (revision, displayed) in (0..).zip(displayed) {
            assert!(f.press(revision, 1).await, "{code} answer {revision}");
            assert!(!f.press(revision, 0).await);
            f.recover().await.unwrap();
            f.check("confirmed", displayed, "active").await;
        }
        assert_eq!(f.mock.lock().unwrap().inputs.len(), 2);
        f.finish().await;
    }
}

#[test]
fn app_answer_reaches_the_engine_without_a_discord_connection_pg() {
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;

                let mut config = crate::config::Config::default();
                config.agents = serde_yaml::from_str(
                    "[{id: relay, name: Relay, provider: claude, channels: {claude: '41'}}]",
                )
                .unwrap();
                config.mobile.cards = true;
                crate::config_live_reload::install(config.clone());
                for (cut_after_press, restoring) in [(false, false), (true, false), (false, true), (true, true)] {
                    let f = fixture().await;
                    super::super::local_api::init(f.port, Some(f.pool.clone()));
                    let registry =
                        Arc::new(crate::services::chat::outbound::registry::new_registry());
                    let mut shared = make_shared_data_for_tests_with_storage(Some(f.pool.clone()));
                    if restoring {
                        Arc::get_mut(&mut shared).unwrap().restart.recovery_started_at -= std::time::Duration::from_secs(61);
                        shared.restart.restoring_inputs.store(true, Ordering::Release);
                        f.mock.lock().unwrap().patch = Some(Code::FORBIDDEN);
                    }
                    let _http = restoring.then(|| crate::services::chat::state::test_rest::install(f.http.clone()));
                    shared.settings.write().await.allowed_channel_ids = vec![41];
                    registry.register("claude".into(), shared.clone()).await;
                    let press = crate::services::chat::questions::Press {
                        card: &f.token,
                        request: "phone",
                        channel: 42,
                        revision: 0,
                        component: "a",
                        input: crate::services::chat::questions::Input::Button,
                    };
                    let live = (!cut_after_press).then_some(&*registry);
                    let oversized = crate::services::chat::questions::Press {
                        card: &f.token, request: "oversized", channel: 42, revision: 0,
                        component: "a", input: crate::services::chat::questions::Input::Choice { values: vec!["x".repeat(crate::services::chat::a2ui::CARD_BYTES)] },
                    };
                    assert!(matches!(app::press(&f.pool, live, 9, oversized).await, Err(crate::services::chat::questions::Refused::Invalid)));
                    assert_eq!(app::read(&f.pool, &f.token).await.ok().unwrap().revision, 0);
                    assert!(app::press(&f.pool, live, 9, press).await.is_ok());
                    if cut_after_press {
                        recover(&shared, &registry);
                    }
                    if restoring {
                        await_within(async {
                            loop {
                                let pictured: bool = sqlx::query_scalar("SELECT displayed_revision<revision AND discord_view='none' FROM discord_chat_cards WHERE card_token=$1")
                                    .bind(&f.token).fetch_one(&f.pool).await.unwrap();
                                if pictured { break; }
                                tokio::task::yield_now().await;
                            }
                        }, WAIT_CAP).await;
                        f.check("pending", 0, "active").await;
                        assert!(f.mock.lock().unwrap().inputs.is_empty());
                        let origin: String = sqlx::query_scalar("SELECT pending_origin FROM discord_chat_cards WHERE card_token=$1")
                            .bind(&f.token).fetch_one(&f.pool).await.unwrap();
                        drop((shared, registry));
                        let mut disabled = config.clone();
                        disabled.mobile.cards = false;
                        crate::config_live_reload::install(disabled);
                        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
                        let shared = make_shared_data_for_tests_with_storage(Some(f.pool.clone()));
                        shared.settings.write().await.allowed_channel_ids = vec![41];
                        registry.register("claude".into(), shared.clone()).await;
                        recover(&shared, &registry);
                        await_within(async {
                            loop {
                                let card = app::read(&f.pool, &f.token).await.ok().unwrap();
                                if card.state == "open" { break; }
                                tokio::task::yield_now().await;
                            }
                        }, WAIT_CAP).await;
                        let inputs = f.mock.lock().unwrap().inputs.clone();
                        assert_eq!(inputs.len(), 1);
                        assert_eq!(inputs[0]["origin_id"], origin);
                        drop((shared, registry));
                        crate::config_live_reload::install(config.clone());
                    } else {
                        await_within(async {
                            loop {
                                if app::read(&f.pool, &f.token).await.is_ok_and(|card| card.state == "open") { break; }
                                tokio::task::yield_now().await;
                            }
                        }, WAIT_CAP).await;
                        drop((shared, registry));
                    }
                    assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
                    f.finish().await;
                }
            });
    });
}

#[tokio::test]
async fn deleted_original_takes_no_more_answers_but_keeps_the_accepted_one_pg() {
    for unknown in [false, true] {
        let f = fixture().await;
        f.mock.lock().unwrap().patch = Some(Code::NOT_FOUND);
        assert!(f.press(0, 1).await);
        if unknown {
            let body: Value = sqlx::query_scalar("SELECT pending_payload FROM discord_chat_cards")
                .fetch_one(&f.pool)
                .await
                .unwrap();
            assert!(cards::claim_pending(&f.pool, "", &body).await);
            assert!(f.recover().await.is_err());
            sqlx::query(
                "UPDATE discord_chat_cards SET delivery_state='pending',displayed_revision=0",
            )
            .execute(&f.pool)
            .await
            .unwrap();
        }
        f.recover().await.unwrap();
        assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
        assert!(!f.press(1, 1).await, "unknown={unknown}");
        f.finish().await;
    }
}

#[tokio::test]
async fn card_that_could_not_be_stored_is_not_reported_as_posted_pg() {
    let _guard = app_cards_enabled();
    let mut large = question();
    let nodes = large["createSurface"]["components"].as_array_mut().unwrap();
    nodes[0]["children"]
        .as_array_mut()
        .unwrap()
        .push(json!("body"));
    nodes.push(json!({"id":"body","component":"Text","text":"가".repeat(4001)}));
    let plain = json!({"version":"1.0","createSurface":{"surfaceId":"note","catalogId":OPENUI,
        "components":[{"id":"root","component":"Text","text":"다 끝났어요."}]}});
    let f = fixture().await;
    f.pool.close().await;
    for card in [large, plain] {
        let at = (ChannelId::new(42), ChannelId::new(41));
        let agent = ("relay", "claude");
        let posted = publish(&f.pool, &f.http, at, agent, &card, (None, None)).await;
        assert!(matches!(
            posted,
            Err(PostError::Status(Code::SERVICE_UNAVAILABLE))
        ));
    }
    f.finish().await;
}

#[tokio::test]
async fn link_only_view_leaves_the_final_question_free_pg() {
    let link = json!({"version":"1.0","createSurface":{"surfaceId":"docs","catalogId":OPENUI,"components":[
        {"id":"root","component":"Row","children":["doc"]},
        {"id":"doc","component":"LinkButton","label":"문서","url":"https://example.org"}
    ]}});
    for (card, expected) in [(link, true), (question(), false)] {
        let f = fixture_for(card).await;
        let scope = answer_scope(&f.pool, "claude");
        let now = chrono::Utc::now();
        let start = now - chrono::Duration::minutes(1);
        let free = auto::free(&scope, 42, 41, "relay", start, now)
            .await
            .unwrap();
        f.finish().await;
        assert_eq!(free, expected);
    }
}

#[tokio::test]
async fn an_unanswered_deadline_closes_the_row_but_an_accepted_answer_outlives_it_pg() {
    let f = fixture().await;
    let until = Some(chrono::Utc::now() + chrono::Duration::hours(1));
    let at = (ChannelId::new(42), ChannelId::new(41));
    let agent = ("relay", "claude");
    let posted = publish(&f.pool, &f.http, at, agent, &question(), (None, until))
        .await
        .unwrap();
    let id: i64 = posted["message_ids"][0].as_str().unwrap().parse().unwrap();
    let read = async || {
        sqlx::query_as::<_, (String, bool)>(
            "SELECT card_token,expires_at=answerable_until FROM discord_chat_cards WHERE card_message_id=$1",
        )
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
    };
    let (token, bounded) = read().await;
    assert!(bounded);
    let accepted_origin = format!("a2ui:{token}:r2:0");
    let answer = json!({"origin_id":accepted_origin,"text":"답"});
    for (revision, payload, bounded) in [(0, None, true), (1, Some(answer), false)] {
        let click = (42, id, 9);
        let from = (revision, None);
        let pressed = cards::press(&f.pool, &token, click, "claude", from, question(), payload);
        assert!(pressed.await.unwrap());
        assert_eq!(read().await.1, bounded, "{revision}");
    }
    cards::settle(
        &f.pool,
        Some(&accepted_origin),
        "pending",
        "confirmed",
        false,
        None,
    )
    .await
    .unwrap();
    assert!(read().await.1);
    let saved_until: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT answerable_until FROM discord_chat_cards WHERE card_token=$1")
            .bind(&token)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        saved_until.map(|at| at.timestamp_millis()),
        until.map(|at| at.timestamp_millis())
    );
    let next_origin = format!("a2ui:{token}:r3:0");
    let click = (42, id, 9);
    assert!(
        cards::press(
            &f.pool,
            &token,
            click,
            "claude",
            (2, None),
            question(),
            Some(json!({"origin_id":next_origin,"text":"다른 답"}))
        )
        .await
        .unwrap()
    );
    cards::displayed(&f.pool, &token, 3, View::Deleted)
        .await
        .unwrap();
    let state: (String, String, bool) = sqlx::query_as("SELECT status,delivery_state,answerable_until<=now() FROM discord_chat_cards WHERE card_token=$1")
        .bind(&token).fetch_one(&f.pool).await.unwrap();
    assert_eq!(state, ("active".into(), "pending".into(), true));
    cards::settle(
        &f.pool,
        Some(&next_origin),
        "pending",
        "confirmed",
        false,
        None,
    )
    .await
    .unwrap();
    assert!(
        !cards::press(
            &f.pool,
            &token,
            click,
            "claude",
            (3, None),
            question(),
            None
        )
        .await
        .unwrap()
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM discord_chat_cards WHERE card_token=$1")
            .bind(&token)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(status, "closed");
    f.finish().await;
}

#[tokio::test]
async fn card_whose_second_part_was_refused_is_not_left_in_the_app_pg() {
    let _guard = app_cards_enabled();
    let f = fixture().await;
    let mut large = question();
    let nodes = large["createSurface"]["components"].as_array_mut().unwrap();
    nodes[0]["children"]
        .as_array_mut()
        .unwrap()
        .push(json!("body"));
    nodes.push(json!({"id":"body","component":"Text","text":"가".repeat(4001)}));
    let sent = f.mock.lock().unwrap().sent.len();
    f.mock.lock().unwrap().send_limit = Some(sent + 1);
    let at = (ChannelId::new(42), ChannelId::new(41));
    let agent = ("relay", "claude");
    let posted = publish(&f.pool, &f.http, at, agent, &large, (None, None)).await;
    assert!(posted.is_err());
    assert_eq!(f.mock.lock().unwrap().sent.len(), sent + 1);
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM discord_chat_cards")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(kept, 1);
    f.finish().await;
}

#[tokio::test]
async fn question_waits_past_a_day_but_not_past_a_new_message_pg() {
    for replied in [false, true] {
        let f = answer_fixture().await;
        sqlx::query(
            "UPDATE discord_chat_cards SET revision=1,displayed_revision=1,
                created_at=created_at-interval '25 hours',expires_at=expires_at-interval '25 hours'",
        )
        .execute(&f.pool)
        .await
        .unwrap();
        cards::expire_answers(&f.pool, "claude").await.unwrap();
        if replied {
            auto::advance(&f.pool, 42, chrono::Utc::now())
                .await
                .unwrap();
        }
        assert_eq!(f.press(1, 0).await, !replied);
        cards::expire_answers(&f.pool, "claude").await.unwrap();
        f.recover().await.unwrap();
        let inputs = f.mock.lock().unwrap().inputs.clone();
        assert_eq!(inputs.len(), usize::from(!replied));
        if let Some(input) = inputs.first() {
            assert!(input["text"].as_str().unwrap().ends_with('네'));
        }
        f.finish().await;
    }
}

#[tokio::test]
async fn oversized_and_buttonless_cards_are_kept_for_the_app_pg() {
    let _guard = app_cards_enabled();
    let f = fixture_for(question()).await;
    let fields: Vec<_> = (0..6)
        .map(|i| json!({"id":format!("q{i}"),"label":"내용"}))
        .collect();
    let form = json!({"version":"1.0","createSurface":{"surfaceId":"survey","catalogId":OPENUI,
        "components":[{"id":"root","component":"Modal","title":"의견","label":"입력","fields":fields}]}});
    let at = (ChannelId::new(42), ChannelId::new(41));
    let enabled = crate::config::snapshot().unwrap();
    crate::config_live_reload::install(crate::config::Config::default());
    let rejected = publish(
        &f.pool,
        &f.http,
        at,
        ("relay", "claude"),
        &form,
        (None, None),
    )
    .await;
    assert!(
        matches!(rejected, Err(PostError::Invalid(reason)) if reason.to_string().contains("1–5 modal fields"))
    );
    assert_eq!(f.mock.lock().unwrap().sent.len(), 1);
    crate::config_live_reload::install((*enabled).clone());
    let mut large = question();
    let nodes = large["createSurface"]["components"].as_array_mut().unwrap();
    nodes[0]["children"]
        .as_array_mut()
        .unwrap()
        .push(json!("body"));
    nodes.push(json!({"id":"body","component":"Text","text":"가".repeat(4001)}));
    let plain = json!({"version":"1.0","createSurface":{"surfaceId":"note","catalogId":OPENUI,
        "components":[{"id":"root","component":"Text","text":"다 끝났어요."}]}});
    for (card, kind, view) in [
        (question(), "card", "card"),
        (large, "card", "text"),
        (form, "card", "text"),
        (plain, "view", "card"),
    ] {
        let at = (ChannelId::new(42), ChannelId::new(41));
        let posted = publish(
            &f.pool,
            &f.http,
            at,
            ("relay", "claude"),
            &card,
            (None, None),
        )
        .await;
        let posted = posted.unwrap();
        assert_eq!(posted["fallback"], view == "text");
        let message = posted["message_ids"][0].as_str().unwrap();
        let row: Option<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(c) FROM discord_chat_cards c WHERE card_message_id::text=$1",
        )
        .bind(message)
        .fetch_optional(&f.pool)
        .await
        .unwrap();
        let row = row.unwrap_or_else(|| panic!("card {message} was not kept"));
        assert_eq!(
            (&row["kind"], &row["discord_view"]),
            (&json!(kind), &json!(view))
        );
        let kept = &row["snapshot"]["createSurface"]["components"];
        assert_eq!(kept, &card["createSurface"]["components"]);
    }
    f.finish().await;
}

#[tokio::test]
async fn expired_pending_card_stops_recovery_pg() {
    let f = fixture().await;
    assert!(f.press(0, 1).await);
    sqlx::query("UPDATE discord_chat_cards SET expires_at=now()")
        .execute(&f.pool)
        .await
        .unwrap();
    f.recover().await.unwrap();
    f.check("pending", 0, "active").await;
    assert!(f.mock.lock().unwrap().inputs.is_empty());
    assert!(f.mock.lock().unwrap().edits.is_empty());
    f.finish().await;
}

#[tokio::test]
async fn a2ui_chart_png_multipart_publication() {
    let f = fixture().await;
    let kinds = ["bar", "stackedBar", "line", "scatter", "pie", "area"];
    let mut charts = vec![json!({"id":"root","component":"Card","children":kinds})];
    for kind in kinds {
        let mut chart = json!({"id":kind,"component":"Chart","kind":kind,"title":"주간 요청","unit":"ms",
            "labels":["MON","TUE","WED","THU","FRI","SAT","SUN"],
            "series":[{"name":"평균","values":[20,40,30,60,45,50,35]},
                      {"name":"최대","values":[35,65,50,null,70,80,60]}]});
        if kind == "pie" {
            chart["series"].as_array_mut().unwrap().truncate(1);
        }
        charts.push(chart);
    }
    let card = json!({"version":"1.0","createSurface":{"surfaceId":"charts","catalogId":OPENUI,"components":charts}});
    let receipt = publish(
        &f.pool,
        &f.http,
        (42.into(), 41.into()),
        ("relay", "claude"),
        &card,
        (None, None),
    )
    .await
    .unwrap();
    assert_eq!(receipt["fallback"], false);
    let wire = f.mock.lock().unwrap().multipart.clone();
    let body = String::from_utf8_lossy(&wire);
    assert!(body.contains("name=\"payload_json\""));
    assert!(body.contains("주간 요청") && body.contains("평균") && body.contains("최대"));
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    std::fs::create_dir_all(&dir).unwrap();
    let mut remaining = wire.as_slice();
    for (i, kind) in kinds.iter().enumerate() {
        assert!(body.contains(&format!("name=\"files[{i}]\"")));
        assert!(body.contains(&format!("filename=\"chart-{i}.png\"")));
        assert!(body.contains(&format!("attachment://chart-{i}.png")));
        let start = remaining
            .windows(8)
            .position(|w| w == b"\x89PNG\r\n\x1a\n")
            .unwrap();
        let png = &remaining[start..];
        let end = png
            .windows(8)
            .position(|w| w == b"IEND\xaeB\x60\x82")
            .unwrap()
            + 8;
        assert_eq!(&png[16..24], b"\0\0\x02\x80\0\0\x01\x68");
        std::fs::write(
            dir.join(format!("i8603-chart-sample-{kind}.png")),
            &png[..end],
        )
        .unwrap();
        remaining = &png[end..];
    }
    assert_eq!(body.matches("image/png").count(), kinds.len());
    assert_eq!(body.matches("\"type\":12").count(), kinds.len());
    let limits = "Chart needs 1–6 equal series of 1–512 points and a 320x200 to 1200x800 canvas";
    for (index, field, value, detail) in [
        (0, "accentColor", json!("red"), "invalid accent color"),
        (1, "series", json!([]), limits),
        (1, "x", json!([1]), limits),
        (1, "width", json!(1201), limits),
        (
            1,
            "kind",
            json!("pie"),
            "Pie needs one series of nonnegative slices and a positive total",
        ),
        (
            1,
            "kind",
            json!("unknown"),
            "invalid Chart kind, dimensions or series",
        ),
    ] {
        let mut card = card.clone();
        card["createSurface"]["components"][index][field] = value;
        let error = publish(
            &f.pool,
            &f.http,
            (42.into(), 41.into()),
            ("relay", "claude"),
            &card,
            (None, None),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, PostError::Invalid(reason) if reason.to_string() == detail));
    }
    assert_eq!(f.mock.lock().unwrap().sent.len(), 1);
    f.finish().await;
}

#[cfg(unix)]
pub fn a2ui_modal_submit_routes_through_intake_gate(handle: GatewayEvent) {
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(modal_roundtrip(false, handle));
    });
}

#[cfg(unix)]
pub fn a2ui_modal_select_is_picked_on_card_and_submitted_with_form(handle: GatewayEvent) {
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(modal_roundtrip(true, handle));
    });
}

#[cfg(unix)]
async fn modal_roundtrip(select: bool, handle: GatewayEvent) {
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    use poise::serenity_prelude::{FullEvent, Interaction};
    let mut config = crate::config::Config::default();
    config.agents = serde_yaml::from_str(
        "[{id: relay, name: Relay, provider: claude, channels: {claude: {id: '41'}}}]",
    )
    .unwrap();
    crate::config_live_reload::install(config);
    let mut card = json!({"version":"1.0","createSurface":{"surfaceId":"survey","catalogId":OPENUI,
        "components":[{"id":"root","component":"Modal","title":"의견","label":"입력",
            "fields":[{"id":"comment","label":"내용","value":"초안"},{"id":"amount","label":"수량","type":"number","value":7}]}]}});
    if select {
        card["createSurface"]["components"][0]["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"reason","label":"사유","type":"select",
                "options":[{"label":"늦음","value":"late"},{"label":"파손","value":"broken"}]}));
    }
    let f = fixture_for(card).await;
    let (revision, index) = if select { (1, 1) } else { (0, 0) };
    let button_id = format!("a2m:{}:{revision}:{index}", f.token);
    let shared = make_shared_data_for_tests_with_storage(Some(f.pool.clone()));
    shared.settings.write().await.owner_user_id = Some(9);
    let data = Data {
        shared,
        token: String::new(),
        provider: ProviderKind::Claude,
    };
    let (_, url, gateway) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let ctx = discord_mock::serenity_context(format!("http://127.0.0.1:{}", f.port), url).await;
    ctx.http.set_application_id(99.into());
    let _rest = crate::services::chat::state::test_rest::install(f.http.clone());
    let mut body = f.mock.lock().unwrap().sent[0].clone();
    if select {
        let rows = &body["components"][0]["components"];
        assert_eq!(rows[0]["components"][0]["type"], 3);
        assert_eq!(rows[1]["components"][0]["disabled"], true);
        let mut pick = f.click(0, 0);
        pick.data.kind = Kind::StringSelect {
            values: vec!["late".into()],
        };
        assert!(component(&ctx, &pick, &data).await.unwrap());
        let mut mock = f.mock.lock().unwrap();
        assert!(mock.private_texts().is_empty());
        assert!(mock.inputs.is_empty());
        body = mock.edits[0].clone();
    }
    let opener = &body["components"][0]["components"][index]["components"][0];
    assert_eq!(opener["custom_id"], button_id);
    assert!(opener.get("disabled").is_none());
    let mut button = f.click(0, 0);
    button.guild_id = Some(12.into());
    button.data.custom_id = button_id;
    let event = FullEvent::InteractionCreate {
        interaction: Interaction::Component(button),
    };
    let edits_before = f.mock.lock().unwrap().edits.len();
    handle(&ctx, &event, &data).await.unwrap();
    let callback = f.mock.lock().unwrap().callbacks[0].clone();
    assert_eq!(callback["type"], 9);
    assert_eq!(callback["data"]["components"][0]["type"], 1);
    assert_eq!(
        callback["data"]["components"][0]["components"][0]["type"],
        4
    );
    for (row, initial) in [(0, "초안"), (1, "7")] {
        assert_eq!(
            callback["data"]["components"][row]["components"][0]["value"],
            initial
        );
    }
    let submission = |user: u64, id: u64, amount: &str| {
        let modal=serde_json::from_value(json!({
            "id":id.to_string(),"application_id":"99","type":5,"guild_id":"12",
            "data":{"custom_id":callback["data"]["custom_id"],"components":[{"type":1,"components":[{"type":4,"custom_id":"comment","value":"확인"}]},
                {"type":1,"components":[{"type":4,"custom_id":"amount","value":amount}]}]},
            "channel_id":"42","user":{"id":user.to_string(),"username":"u","discriminator":null},
            "token":"t","version":1,"locale":"ko","entitlements":[],
            "attachment_size_limit":1,"message":message()
        })).unwrap();
        FullEvent::InteractionCreate {
            interaction: Interaction::Modal(modal),
        }
    };
    super::super::local_api::with_scoped_for_tests(f.port, Some(f.pool.clone()), async {
        handle(&ctx, &submission(10, 9002, "1"), &data)
            .await
            .unwrap();
        assert!(f.mock.lock().unwrap().inputs.is_empty());
        for (id, bad) in [(9005, "1,2"), (9006, "")] {
            handle(&ctx, &submission(9, id, bad), &data).await.unwrap();
            assert!(f.mock.lock().unwrap().inputs.is_empty());
        }
        let (a, b) = (
            submission(9, 9003, "-1,245.25"),
            submission(9, 9004, "-1,245.25"),
        );
        tokio::try_join!(handle(&ctx, &a, &data), handle(&ctx, &b, &data)).unwrap();
    })
    .await;
    {
        let m = f.mock.lock().unwrap();
        assert_eq!(m.callbacks.len(), 6);
        assert!(
            m.callbacks[1..]
                .iter()
                .all(|c| c["type"] == 5 && c["data"]["flags"] == 64)
        );
        assert_eq!(m.inputs.len(), 1);
        assert_eq!(
            m.inputs[0]["origin_id"],
            format!("a2ui-modal:{}:r{}:{index}", f.token, revision + 1)
        );
        let mut expected = json!({"comment":"확인","amount":-1245.25});
        if select {
            expected["reason"] = json!("late");
        }
        assert_eq!(m.inputs[0]["text"], expected.to_string());
        assert!(m.edits.len() > edits_before);
    }
    gateway.abort();
    drop(data);
    f.finish().await;
}

#[cfg(unix)]
fn on_desk(
    kind: crate::services::session_host::HostKind,
    (id, parent): (u64, Option<u64>),
    check: impl AsyncFnOnce(&mut Desk<'_>),
) {
    with_desk(kind, (id, parent), false, check)
}

#[cfg(unix)]
pub fn only_authorized_discord_humans_can_pick_pg(handle: GatewayEvent) {
    crate::config::snapshot_reader_support::isolated(|| {
        crate::test_support::wait::join_within(
            std::thread::spawn(move || check_discord_pick(handle)),
            WAIT_CAP,
        );
    });
}

#[cfg(unix)]
fn check_discord_pick(handle: GatewayEvent) {
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    use crate::services::session_host::HostKind;
    use poise::serenity_prelude::{FullEvent, Interaction};
    with_registered_desk(HostKind::HerdrCore, 86_030_061, async |desk| {
        let shared = desk.rig.shared.clone();
        shared.settings.write().await.owner_user_id = Some(77);
        let data = Data {
            shared,
            provider: ProviderKind::Claude,
            token: String::new(),
        };
        let (_, port, server, mock) = mock_http().await;
        let (_, url, gateway) = discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let ctx = discord_mock::serenity_context(format!("http://127.0.0.1:{port}"), url).await;
        ctx.http.set_application_id(99.into());
        let command = "rm -- /tmp/fixture";
        let hook = desk.permission("Bash", json!({"tool_input":{"command":command}}));
        let card = desk.shown(1).await;
        let _active = crate::services::chat::status::claim_kinded(
            &data.shared,
            desk.rig.channel.get(),
            crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent,
        )
        .await;
        let registry = data.shared.health_registry().unwrap();
        bot_http::clients(&registry)
            .set_utility_bot_user_id_for_tests(
                crate::domain::bot_role::UtilityBotRole::Command,
                201,
            )
            .await;
        data.shared.settings.write().await.allowed_bot_ids = vec![202];
        for author in [201u64, 202] {
            let mut new_message: poise::serenity_prelude::Message =
                serde_json::from_value(message()).unwrap();
            new_message.id = (1_400_000_000_000_000_000 + author).into();
            new_message.channel_id = desk.rig.channel.get().into();
            new_message.guild_id = Some(12.into());
            new_message.author.id = author.into();
            new_message.author.bot = true;
            new_message.content = "허용".into();
            let event = FullEvent::Message { new_message };
            handle(&ctx, &event, &data).await.unwrap();
            assert!(!hook.is_finished() && desk.keys().is_empty());
            assert_eq!(buttons(&desk.shown(1).await), buttons(&card));
            assert!(desk.core.world().sessions[0].typed.is_empty());
        }
        for (user, guild, bot, webhook, accepted) in [
            (78, 12, false, false, false),
            (77, 13, false, false, false),
            (77, 12, true, false, false),
            (77, 12, false, true, false),
            (77, 12, false, false, true),
        ] {
            let mut button = click("permission", 0, 0);
            button.channel_id = desk.rig.channel.get().into();
            button.message.id = 1.into();
            button.message.channel_id = button.channel_id;
            button.message.author.bot = true;
            button.message.webhook_id = webhook.then(|| 123.into());
            button.user.id = user.into();
            button.user.bot = bot;
            button.guild_id = Some(guild.into());
            button.data.custom_id = buttons(&card)[usize::from(accepted)].1.clone();
            let event = FullEvent::InteractionCreate {
                interaction: Interaction::Component(button),
            };
            handle(&ctx, &event, &data).await.unwrap();
            if !accepted {
                assert!(!hook.is_finished() && desk.keys().is_empty());
                assert_eq!(buttons(&desk.shown(1).await), buttons(&card));
            }
            let reply = mock.lock().unwrap().edits.pop().unwrap();
            assert_eq!(
                reply["content"]
                    .as_str()
                    .unwrap()
                    .contains("답을 전달하는 중이에요"),
                accepted,
                "{user} {guild} {bot}"
            );
        }
        let sending = desk.card(Method::PATCH, 1, "답을 전달하는 중이에요.").await;
        assert!(!sending.to_string().contains("접수"));
        desk.closed_with(1, "‘거절’ 답을 접수했어요").await;
        assert_eq!(
            hook.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
            "deny"
        );
        assert!(desk.keys().is_empty());
        gateway.abort();
        server.abort();
    });
}

#[cfg(unix)]
#[test]
fn a_permission_click_counts_only_from_an_allowed_person_for_every_provider_pg() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    crate::config::snapshot_reader_support::isolated(|| {
        runtime.block_on(check_permission_clicks());
    });
}

#[cfg(unix)]
async fn check_permission_clicks() {
    use super::super::session_choice;
    use crate::db::postgres::shared_config::{Setting, insert_choice};
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::state::test_rest;

    let channel = 86_030_061u64;
    const TAKEN: &str = "이미 답했거나 닫힌 선택이에요.";
    const SENDING: &str = "답을 전달하는 중이에요. 결과는 카드에 표시할게요.";
    type RefusedCase = (&'static str, &'static str, fn(&mut ComponentInteraction));
    let refused: [RefusedCase; 5] = [
        (
            "another person",
            "이 봇을 사용할 권한이 없어요.",
            |c| c.user.id = 78.into(),
        ),
        ("bot", TAKEN, |c| c.user.bot = true),
        ("system", TAKEN, |c| c.user.system = true),
        ("webhook", TAKEN, |c| {
            c.message.webhook_id = Some(123.into())
        }),
        ("another server", TAKEN, |c| c.guild_id = Some(13.into())),
    ];
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (http, _, server, _) = mock_http().await;
    let _rest = test_rest::install(Arc::new(http));
    for name in ["claude", "codex", "antigravity"] {
        let provider = ProviderKind::from_str(name).unwrap();
        let mut config = crate::config::Config::default();
        let agent = json!({"id":"relay","name":"Relay","provider":name,
            "channels":{name:{"id":channel.to_string()}}});
        config.agents = vec![serde_json::from_value(agent).unwrap()];
        crate::config_live_reload::install(config);
        let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        let mut settings = shared.settings.write().await;
        (settings.provider, settings.owner_user_id) = (provider.clone(), Some(77));
        drop(settings);
        let (nonce, opened) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4());
        let card = json!({"boot":opened,"provider":name,"bot":shared.token_hash,"nonce":nonce,
            "opened":opened,"guild":12,"channel":channel,"message":8,"state":"open","revision":1,"shown":1,
            "prompt":{"title":"t","text":"pwd","choices":["allow_once","deny"]}});
        let raw = card.to_string();
        insert_choice(&pool, &nonce, &raw).await.unwrap();
        let stored = async || -> Value {
            let raw = Setting("session_choice", &nonce).read(&pool).await.unwrap();
            serde_json::from_str(&raw.unwrap()).unwrap()
        };
        let mut allow = click("permission", 0, 0);
        allow.data.custom_id = format!("sc:{nonce}:{opened}:1:0");
        allow.channel_id = channel.into();
        allow.guild_id = Some(12.into());
        allow.user.id = 77.into();
        allow.message.channel_id = allow.channel_id;
        allow.message.author.bot = true;
        let press = async |click: &ComponentInteraction| {
            let access =
                shared.choice_access(crate::services::chat::ids::channel_id(click.channel_id));
            session_choice::receipt(session_choice::click(&pool, access, click, &provider).await)
        };
        for (who, reply, change) in refused {
            let mut other = allow.clone();
            change(&mut other);
            assert_eq!(press(&other).await, reply, "{name}: {who}");
            assert_eq!(stored().await, card, "{name}: {who}");
        }
        assert_eq!(press(&allow).await, SENDING, "{name}");
        assert_eq!(press(&allow).await, TAKEN, "{name}");
        assert_eq!(stored().await["picked"], json!([0, 77]), "{name}");
    }
    server.abort();
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[test]
fn a_card_reports_one_pick_and_distinguishes_a_window_close_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_080, None), async |desk| {
        let writer = CapturingWriter::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(writer.clone())
            .with_env_filter(crate::logging::DEFAULT_TRACING_DIRECTIVE)
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        let _capture = tracing::subscriber::set_default(subscriber);
        let hook = desk.permission("Bash", json!({"tool_input":{"command":"rm private-name"}}));
        let card = desk.shown(1).await;
        assert!(desk.press(1, &card, 1).await);
        await_within(hook, WAIT_CAP).await.unwrap();
        desk.closed_with(1, "거절").await;
        assert!(!desk.press(1, &card, 0).await);
        desk.folder().await;
        desk.shown(2).await;
        desk.core.world().sessions[0].report("idle");
        desk.tick().await;
        desk.disabled(2).await;
        let log = String::from_utf8(writer.0.lock().unwrap().clone()).unwrap();
        let events: Vec<_> = log
            .lines()
            .filter(|s| s.contains("choice_answered"))
            .collect();
        assert_eq!(events.len(), 2);
        assert!(events[0].contains("channel_id=86030080") && events[0].contains("claude"));
        assert!(events[0].contains("permission") && events[0].contains("deny"));
        assert!(events[0].contains("elapsed_ms=") && events[0].contains("message_id=1"));
        assert!(events[1].contains("folder_trust") && events[1].contains("closed_without_click"));
        assert!(!events[0].contains("private-name") && !events[1].contains("/tmp/workspace"));
    });
}

#[cfg(unix)]
#[test]
fn pending_codex_trust_reports_the_unregistered_folder_once_pg() {
    let host = crate::services::session_host::HostKind::HerdrCore;
    provider_desk(
        Some(ProviderKind::Codex),
        host,
        (86_032_780, Some(86_032_781)),
        true,
        async |desk| {
            let dir = desk
                .rig
                .root
                .path()
                .canonicalize()
                .unwrap()
                .join("unregistered folder");
            std::fs::create_dir(&dir).unwrap();
            {
                let mut world = desk.core.world();
                world.startup_trust = true;
                world.sessions[0].cwd = json!(dir);
            }
            desk.ask("permission", "").await;
            let card = desk.shown(1).await;
            let body = card.to_string();
            assert!(
                body.contains(dir.to_str().unwrap())
                    && body.contains("test-node")
                    && body.contains("훅이 명령"),
                "{card}"
            );
            assert_eq!(
                buttons(&card).into_iter().map(|b| b.0).collect::<Vec<_>>(),
                ["신뢰", "거절"]
            );
            desk.tick().await;
            desk.core.world().sessions[0].report("idle");
            desk.tick().await;
            desk.disabled(1).await;
            assert!(!desk.press(1, &card, 0).await);
            assert_eq!(desk.posts(), 1);
            assert!(desk.keys().is_empty() && desk.core.world().sessions[0].typed.is_empty());
        },
    );
}

#[cfg(unix)]
#[test]
fn a_pending_folder_trust_checks_the_same_host_and_directory_pg() {
    use super::super::watch::activity::choice_window::CHOICE_WINDOWS;
    use crate::services::session_host::{HostKind, registry::attach_command};
    use std::fs;
    for (kind, id) in [
        (HostKind::HerdrCore, 86_030_048),
        (HostKind::Rex, 86_030_049),
    ] {
        with_desk(kind, (id, None), true, async |desk| {
            let _socket = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "HC_SOCKET",
                &desk.core.socket(),
            );
            desk.core.world().startup_trust = kind == HostKind::HerdrCore;
            let root = desk.rig.root.path().canonicalize().unwrap();
            let repo = root.join("main repo");
            let work = root.join("workspace");
            fs::create_dir(&work).unwrap();
            if kind == HostKind::HerdrCore {
                let admin = repo.join(".git/worktrees/topic");
                fs::create_dir_all(&admin).unwrap();
                fs::create_dir(repo.join(".git/objects")).unwrap();
                fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
                fs::write(work.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
                fs::write(admin.join("commondir"), "../..\n").unwrap();
                fs::write(admin.join("gitdir"), format!("{}/.git\n", work.display())).unwrap();
            }
            desk.core.world().sessions[0].cwd = json!(work);
            desk.ask(
                "permission",
                if kind == HostKind::HerdrCore {
                    ""
                } else {
                    "trust this folder"
                },
            )
            .await;
            let card = desk.shown(1).await;
            let body = card.to_string();
            let labels: Vec<_> = buttons(&card).into_iter().map(|b| b.0).collect();
            assert_eq!(labels, ["신뢰", "거절"]);
            assert!(
                body.contains("test-node")
                    && body.contains("/workspace")
                    && body.contains("훅이 명령")
            );
            let at = CHOICE_WINDOWS.borrow().active[&id]
                .as_ref()
                .unwrap()
                .location
                .clone()
                .unwrap();
            assert!(!body.contains(&at.socket_addr), "{card}");
            assert!(
                !body.contains("hc attach") && !body.contains("rex focus"),
                "{card}"
            );
            if kind == HostKind::HerdrCore {
                assert!(body.contains(repo.to_str().unwrap()) && body.contains("저장소 전체"));
                assert!(!body.contains("홈 폴더"));
                let mut wrong = at.clone();
                wrong.pane_id = "t1;echo".into();
                assert!(attach_command(&wrong).is_none());
                wrong = at;
                wrong.socket_addr.push_str(".other");
                assert!(attach_command(&wrong).is_none());
            }
            assert_eq!(desk.posts(), 1);
            assert!(!body.contains("<@77>"));
            if kind == HostKind::HerdrCore {
                assert!(desk.press(1, &card, 0).await);
                await_within(desk.keyed.notified(), WAIT_CAP).await;
                assert_eq!(desk.keys(), ["down", "enter"]);
            } else {
                assert!(body.contains("저장소와 홈 폴더가 함께 포함될 수 있어요"));
                desk.core.world().sessions[0].cwd = json!("/tmp/other");
                assert!(desk.press(1, &card, 0).await);
                desk.disabled(1).await;
                assert!(desk.keys().is_empty());
            }
        });
    }
}

#[cfg(unix)]
#[test]
fn agy_folder_trust_is_one_nonblocking_notice_until_the_window_closes_pg() {
    use crate::services::session_host::HostKind;
    for (kind, id, parent) in [
        (HostKind::HerdrCore, 86_032_410, None),
        (HostKind::Rex, 86_032_411, Some(86_032_412)),
    ] {
        provider_desk(
            Some(ProviderKind::Antigravity),
            kind,
            (id, parent),
            false,
            async |desk| {
                desk.core.world().sessions[0].cwd = json!("/tmp/fresh project");
                desk.ask("permission", "Trust this folder?").await;
                let card = desk.shown(1).await;
                let body = card.to_string();
                assert!(buttons(&card).is_empty(), "{card}");
                assert!(
                    ["test-node", "/tmp/fresh project", "폴더 신뢰", "터미널"]
                        .iter()
                        .all(|shown| body.contains(shown)),
                    "{card}"
                );
                assert_eq!(
                    super::super::session_choice::waiting(&desk.rig.shared, id).await,
                    Ok(None)
                );
                desk.ask("permission", "Trust this folder?").await;
                if parent.is_some() {
                    desk.restart(|_| {}).await;
                    desk.card(Method::PATCH, 1, "폴더 신뢰").await;
                    desk.answerable(1).await;
                    desk.core.world().sessions[0].end(Some(0));
                } else {
                    desk.core.world().sessions[0].report("working");
                }
                desk.tick().await;
                desk.card(Method::PATCH, 1, "창이 닫혔어요").await;
                assert_eq!(desk.posts(), 1);
                assert!(desk.keys().is_empty());
            },
        );
    }
}

#[cfg(unix)]
#[test]
fn permission_hook_survives_gateway_restart_pg() {
    permission_reconnect(false);
}

#[cfg(unix)]
#[test]
fn permission_hook_rejects_unverified_gateway_pg() {
    permission_reconnect(true);
}

#[cfg(unix)]
const PERMISSION_ENDPOINT: &str = "ADK_TEST_PERMISSION_ENDPOINT";
#[cfg(unix)]
const PERMISSION_PROVIDER: &str = "ADK_TEST_PERMISSION_PROVIDER";
#[cfg(unix)]
const PERMISSION_LIFETIME: &str = "ADK_TEST_PERMISSION_LIFETIME";

#[cfg(unix)]
fn relayed_permission() -> bool {
    use crate::services::claude_tui::hook_relay;
    let Ok(endpoint) = std::env::var(PERMISSION_ENDPOINT) else {
        return false;
    };
    let provider = std::env::var(PERMISSION_PROVIDER).unwrap();
    if let Ok(seconds) = std::env::var(PERMISSION_LIFETIME) {
        let lifetime = std::time::Duration::from_secs(seconds.parse().unwrap());
        hook_relay::set_permission_lifetime_for_tests(lifetime);
    }
    hook_relay::run_cli(&endpoint, &provider, "PermissionRequest", "parent").unwrap();
    true
}

#[cfg(unix)]
async fn permission_hook(
    desk: &Desk<'_>,
    endpoint: String,
    request: &Value,
    lifetime: Option<u64>,
) -> tokio::process::Child {
    use crate::services::tui_prompt_dedupe::binding_context::context_path;
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    const RM_WAIT: &str = "CLAUDE_CODE_DISABLE_DANGEROUS_RM_TIMEOUT";
    let provider = desk.owner.provider.as_str();
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(PERMISSION_ENDPOINT, endpoint)
        .env(PERMISSION_PROVIDER, provider)
        .env(
            "AGENTDESK_BINDING_CONTEXT",
            context_path(provider, &desk.nonce).unwrap(),
        )
        .env_remove(RM_WAIT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    if provider == "claude" {
        command.env(RM_WAIT, "1");
    }
    if let Some(seconds) = lifetime {
        command.env(PERMISSION_LIFETIME, seconds.to_string());
    }
    let mut hook = command.spawn().unwrap();
    let mut stdin = hook.stdin.take().unwrap();
    stdin
        .write_all(request.to_string().as_bytes())
        .await
        .unwrap();
    hook
}

#[cfg(unix)]
#[test]
fn codex_permission_buttons_answer_the_waiting_hook_once_pg() {
    use crate::services::claude_tui::hook_server;
    use crate::services::session_host::HostKind;
    if relayed_permission() {
        return;
    }
    for (kind, id, parent, outcome) in [
        (HostKind::HerdrCore, 86_030_094, Some(86_030_095), "allow"),
        (HostKind::Rex, 86_030_096, None, "deny"),
        (HostKind::Rex, 86_030_097, None, "cancel"),
        (HostKind::HerdrCore, 86_030_098, None, "expire"),
        (HostKind::Rex, 86_030_099, None, "finish"),
    ] {
        let codex = Some(ProviderKind::Codex);
        provider_desk(codex, kind, (id, parent), false, async |desk| {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let app =
                hook_server::hook_receiver_router_with_state(hook_server::HookServerState::new());
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            crate::services::tui_prompt_dedupe::register_tmux_channel(&desk.owner.logical_key, id);
            let session = uuid::Uuid::new_v4().to_string();
            let cwd = desk.rig.root.path().canonicalize().unwrap();
            let rollout = cwd.join(format!("rollout-2026-12-31T00-00-00-{session}.jsonl"));
            let meta = json!({"type":"session_meta","payload":{"id":session,"source":"cli",
                "originator":"codex-tui","cwd":cwd,"timestamp":chrono::Utc::now()}});
            std::fs::write(&rollout, format!("{meta}\n")).unwrap();
            let request = json!({"session_id":session,"turn_id":"turn",
                "transcript_path":rollout,"cwd":cwd,"hook_event_name":"PermissionRequest","model":"m",
                "permission_mode":"default","tool_name":"Bash",
                "tool_input":{"command":"touch note","description":"메모 만들기"}});
            let earlier = (outcome == "deny").then(|| desk.claude_permission("touch earlier"));
            let lifetime = (outcome == "expire").then_some(15);
            let mut hook = permission_hook(desk, endpoint, &request, lifetime).await;
            let card = tokio::select! {
                card = desk.shown(1) => card,
                _ = hook.wait() => panic!("hook exited without waiting for a button"),
            };
            assert!(card.to_string().contains("Codex 권한 요청"), "{card}");
            assert!(card.to_string().contains("touch note"), "{card}");
            assert_eq!(
                buttons(&card).into_iter().map(|b| b.0).collect::<Vec<_>>(),
                ["이번 한 번 허용", "거절"]
            );
            for presser in [(78, false), (77, true)] {
                assert!(!desk.press_as(presser, 1, &card, 0).await, "{presser:?}");
                assert_eq!(buttons(&desk.shown(1).await), buttons(&card));
                assert!(hook.try_wait().unwrap().is_none(), "{presser:?}");
            }
            if outcome == "cancel" {
                hook.kill().await.unwrap();
                desk.closed_with(1, "카드 대기가 끝났어요.").await;
                assert!(!desk.press(1, &card, 0).await);
            } else {
                let expires = matches!(outcome, "expire" | "finish");
                if outcome == "finish" {
                    let stop = json!({"session_id":session,"turn_id":"turn","transcript_path":rollout,
                        "stop_hook_active":false,"last_assistant_message":"아직 응답이 없어요"});
                    desk.codex_hook("Stop", stop).await;
                }
                let answer = if expires { "deny" } else { outcome };
                let at = usize::from(answer == "deny");
                if !expires {
                    assert!(desk.press(1, &card, at).await);
                    assert!(!desk.press(1, &card, 1 - at).await);
                }
                let output = await_within(hook.wait_with_output(), WAIT_CAP)
                    .await
                    .unwrap();
                let reply = json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest",
                    "decision":{"behavior":answer}}})
                .to_string();
                let stdout = String::from_utf8(output.stdout).unwrap();
                assert_eq!(stdout.matches(&reply).count(), 1, "{stdout}");
                let closed = match outcome {
                    "finish" => "Codex가 답을 받지 못하고 끝나 실행하지 않았어요.",
                    "expire" => "카드 대기가 끝났어요.",
                    _ => "접수",
                };
                desk.closed_with(1, closed).await;
                assert!(!desk.press(1, &card, 0).await);
            }
            if let Some(earlier) = earlier {
                assert!(!earlier.is_finished());
                earlier.abort();
            }
            assert_eq!(desk.posts(), 1);
            assert!(desk.keys().is_empty());
            server.abort();
        });
    }
}

#[cfg(unix)]
#[test]
fn a_tool_permission_notifies_the_owner_once_in_channels_and_threads_pg() {
    use crate::services::session_host::HostKind;
    for (kind, id, parent) in [
        (HostKind::HerdrCore, 86_032_501, Some(86_032_502)),
        (HostKind::Rex, 86_032_503, None),
    ] {
        on_desk(kind, (id, parent), async |desk| {
            let hook = desk.permission("Bash", json!({"tool_input":{"command":"touch note"}}));
            let card = desk.shown(1).await;
            assert!(desk.press(1, &card, 1).await);
            await_within(hook, WAIT_CAP).await.unwrap();
            desk.closed_with(1, "접수").await;
            let sent = desk.sent.borrow().clone();
            let notified: Vec<_> = sent
                .iter()
                .filter(|(.., body)| body["allowed_mentions"]["users"] == json!(["77"]))
                .map(|(how, ..)| how.clone())
                .collect();
            assert_eq!(notified, [Method::POST]);
            for (.., body) in &sent {
                assert_eq!(body["components"].as_array().unwrap().len(), 1);
                assert_eq!(body["components"][0]["components"][0]["content"], "<@77>");
            }
        });
    }
}

#[cfg(unix)]
#[test]
fn a_tool_permission_mentions_only_the_allowed_turn_requester_pg() {
    use crate::services::provider::CancelToken;
    use crate::services::session_host::HostKind;
    on_desk(HostKind::HerdrCore, (86_032_504, None), async |desk| {
        let shared = &desk.rig.shared;
        shared.settings.write().await.allowed_user_ids = vec![78];
        let started = crate::services::chat::mailbox_try_start_turn(
            shared,
            desk.rig.channel.get().into(),
            Arc::new(CancelToken::new()),
            78.into(),
            401.into(),
        );
        assert!(started.await);
        let hook = desk.permission("Bash", json!({"tool_input":{"command":"touch note"}}));
        let card = desk.shown(1).await;
        assert!(desk.press(1, &card, 1).await);
        await_within(hook, WAIT_CAP).await.unwrap();
        let sent = desk.sent.borrow();
        let (_, _, body) = sent.iter().find(|(how, ..)| *how == Method::POST).unwrap();
        assert_eq!(body["allowed_mentions"]["users"], json!(["78"]));
        assert_eq!(body["components"][0]["components"][0]["content"], "<@78>");
        assert!(!body.to_string().contains("<@77>"));
    });
}

#[cfg(unix)]
#[test]
fn an_unanswered_permission_is_denied_once_at_its_deadline_across_restarts_pg() {
    use crate::services::claude_tui::hook_server;
    use crate::services::session_host::HostKind;
    use axum::response::IntoResponse;
    use chrono::{Duration, Utc};
    use tower::ServiceExt;
    if relayed_permission() {
        return;
    }
    #[derive(Clone, Copy, PartialEq)]
    enum Case {
        Running,
        ExpiredWhileDown,
        TimeLeftAfterRestart,
        PressedFirst,
    }
    use Case::*;
    for (kind, id, parent, case) in [
        (HostKind::HerdrCore, 86_032_511, Some(86_032_512), Running),
        (HostKind::Rex, 86_032_513, None, ExpiredWhileDown),
        (HostKind::HerdrCore, 86_032_514, None, TimeLeftAfterRestart),
        (HostKind::Rex, 86_032_515, None, PressedFirst),
    ] {
        on_desk(kind, (id, parent), async |desk| {
            let down = Arc::new(Notify::new());
            let gateway = down.clone();
            let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
                let down = gateway.clone();
                async move {
                    let state = hook_server::HookServerState::new();
                    let router = hook_server::hook_receiver_router_with_state(state);
                    tokio::select! {
                        () = down.notified() => Code::SERVICE_UNAVAILABLE.into_response(),
                        response = router.oneshot(request) => response.unwrap(),
                    }
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let request = json!({"prompt_id":"turn","tool_name":"Bash","tool_input":{"command":"touch note"}});
            let hook = permission_hook(desk, endpoint, &request, None).await;
            let card = desk.shown(1).await;
            let end = sqlx::query_scalar::<_, chrono::DateTime<Utc>>(
                "SELECT (value::jsonb->>'deadline')::timestamptz FROM kv_meta
                 WHERE key LIKE 'session_choice:%'",
            );
            let end = end.fetch_one(desk.rig.pool()).await.unwrap().timestamp();
            let until = format!("<t:{end}:T>까지 누르지 않으면 자동으로 거절해요.");
            assert!(card.to_string().contains(&until), "{card}");
            if case != Running {
                desk.stop().await;
                down.notify_waiters();
            }
            if case == PressedFirst {
                assert!(desk.press(1, &card, 0).await);
            }
            let left = Duration::seconds(if matches!(case, Running | TimeLeftAfterRestart) {
                3
            } else {
                -1
            });
            let deadline = Utc::now() + left;
            sqlx::query(
                "UPDATE kv_meta SET value=jsonb_set(value::jsonb,'{deadline}',to_jsonb($1::text))::text
                 WHERE key LIKE 'session_choice:%' RETURNING pg_notify('adk_session_choice','')",
            )
            .bind(deadline.to_rfc3339())
            .execute(desk.rig.pool())
            .await
            .unwrap();
            if case != Running {
                desk.serving = tokio::spawn(super::super::session_choice::follow(
                    Arc::downgrade(&desk.rig.shared),
                    ProviderKind::Claude,
                ));
            }
            let output = await_within(hook.wait_with_output(), WAIT_CAP)
                .await
                .unwrap();
            assert!(Utc::now() >= deadline);
            let (behavior, result) = if case == PressedFirst {
                ("allow", "접수")
            } else {
                ("deny", "10분 동안 누르지 않아 거절했어요.")
            };
            let reply = json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":behavior}}});
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert_eq!(stdout.matches(&reply.to_string()).count(), 1, "{stdout}");
            desk.closed_with(1, result).await;
            assert!(!desk.press(1, &card, 0).await);
            assert_eq!(desk.posts(), 1);
            assert!(desk.keys().is_empty());
            server.abort();
        });
    }
}

#[cfg(unix)]
#[test]
fn a_permission_claude_ended_closes_its_card_and_shows_the_next_one_pg() {
    use crate::services::claude_tui::hook_server;
    use crate::services::session_host::HostKind;
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tower::ServiceExt;
    if relayed_permission() {
        return;
    }
    for (kind, id, parent, ended_while_down) in [
        (HostKind::HerdrCore, 86_032_521, Some(86_032_522), false),
        (HostKind::Rex, 86_032_523, None, true),
    ] {
        on_desk(kind, (id, parent), async |desk| {
            let (down, lost) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
            let gateway = (down.clone(), lost.clone());
            let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
                let (down, lost) = gateway.clone();
                async move {
                    if down.load(Ordering::SeqCst) {
                        return Code::SERVICE_UNAVAILABLE.into_response();
                    }
                    let state = hook_server::HookServerState::new();
                    let router = hook_server::hook_receiver_router_with_state(state);
                    tokio::select! {
                        () = lost.notified() => Code::SERVICE_UNAVAILABLE.into_response(),
                        response = router.oneshot(request) => response.unwrap(),
                    }
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let call = json!({"tool_input":{"command":"mkdir third"}});
            let request = json!({"prompt_id":"turn","tool_name":"Bash",
                "tool_input":{"command":"mkdir third"}});
            let hook = permission_hook(desk, endpoint.clone(), &request, None).await;
            let card = desk.shown(1).await;
            if ended_while_down {
                desk.stop().await;
                down.store(true, Ordering::SeqCst);
                lost.notify_waiters();
            }
            desk.hook("PermissionDenied", "Bash", Some("t1"), call)
                .await;
            if ended_while_down {
                down.store(false, Ordering::SeqCst);
                desk.serving = tokio::spawn(super::super::session_choice::follow(
                    Arc::downgrade(&desk.rig.shared),
                    ProviderKind::Claude,
                ));
            }
            desk.closed_with(1, "시간이 지나 실행하지 않았어요.").await;
            assert!(!desk.press(1, &card, 0).await);
            let output = await_within(hook.wait_with_output(), WAIT_CAP)
                .await
                .unwrap();
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert!(!stdout.contains("behavior"), "{stdout}");
            let next = desk.permission("Bash", json!({"tool_input":{"command":"mkdir fourth"}}));
            let card = desk.shown(2).await;
            assert!(desk.press(2, &card, 1).await);
            assert_eq!(
                next.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
                "deny"
            );
            let call = json!({"prompt_id":"turn","tool_name":"Bash",
                "tool_input":{"command":"mkdir fifth"}});
            let late = permission_hook(desk, endpoint, &call, None).await;
            desk.shown(3).await;
            let (nonce, (seq, request, _)) = hook_server::permission("claude", id, None).unwrap();
            let written = hook_server::decide(&nonce, seq, &request, json!("allow"));
            let ended = hook_server::HookEventKind::PermissionDenied;
            hook_server::note_choice_hook(&nonce, &ended, &call, chrono::Utc::now());
            assert_eq!(written.unwrap().recv().await, None);
            let output = await_within(late.wait_with_output(), WAIT_CAP)
                .await
                .unwrap();
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert!(!stdout.contains("behavior"), "{stdout}");
            desk.closed_with(3, "시간이 지나 실행하지 않았어요.").await;
            assert_eq!(desk.posts(), 3);
            server.abort();
        });
    }
}

#[cfg(unix)]
fn permission_reconnect(forged: bool) {
    use crate::services::claude_tui::hook_server;
    use crate::services::session_host::HostKind;
    use axum::response::IntoResponse;
    use tower::ServiceExt;

    if relayed_permission() {
        return;
    }
    use Reconnect::*;
    #[derive(Clone, Copy)]
    enum Reconnect {
        AnswerAfter,
        StopWhileDown,
        AnswerBefore,
        NoAnswer,
        Unverified,
    }
    let cases = [
        (
            HostKind::HerdrCore,
            86_030_071,
            Some(86_030_072),
            AnswerAfter,
        ),
        (HostKind::Rex, 86_030_073, None, StopWhileDown),
        (HostKind::Rex, 86_030_075, None, AnswerBefore),
        (HostKind::Rex, 86_030_076, None, NoAnswer),
    ];
    let spoof = [(HostKind::Rex, 86_030_074, None, Unverified)];
    let trials = if forged { &spoof[..] } else { &cases[..] };
    for &(kind, id, parent, trial) in trials {
        let stopped = matches!(trial, StopWhileDown);
        let clicked = matches!(trial, AnswerBefore);
        let unanswered = matches!(trial, NoAnswer);
        on_desk(kind, (id, parent), async |desk| {
            let disconnect = Arc::new(Notify::new());
            let signal = disconnect.clone();
            let dropped = Arc::new(Notify::new());
            let lost = dropped.clone();
            let resume = Arc::new(Notify::new());
            let gate = resume.clone();
            let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
                let (signal, lost, gate) = (signal.clone(), lost.clone(), gate.clone());
                let fresh = first.swap(false, std::sync::atomic::Ordering::Relaxed);
                async move {
                    if !fresh && forged {
                        return Json(json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}})).into_response();
                    }
                    let router = hook_server::hook_receiver_router_with_state(hook_server::HookServerState::new());
                    tokio::select! {
                        _ = signal.notified() => {
                            lost.notify_one();
                            gate.notified().await;
                            Code::SERVICE_UNAVAILABLE.into_response()
                        },
                        response = router.oneshot(req) => response.unwrap(),
                    }
                }
            });
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let command = if matches!(trial, AnswerAfter) {
                format!("printf {}", "x".repeat(4100))
            } else {
                "printf x".to_owned()
            };
            let request =
                json!({"prompt_id":"turn","tool_name":"Bash","tool_input":{"command":command}});
            let mut hook = permission_hook(desk, endpoint, &request, None).await;
            let old = desk.shown(1).await;
            desk.stop().await;
            if clicked {
                assert!(desk.press(1, &old, 1).await);
            } else if matches!(trial, AnswerAfter) {
                tokio::time::sleep(std::time::Duration::from_millis(5100)).await;
            }
            disconnect.notify_one();
            await_within(dropped.notified(), WAIT_CAP).await;
            if stopped {
                desk.hook("Stop", "", None, json!({})).await;
            }
            resume.notify_one();
            if !stopped && !forged {
                desk.ask("permission", &format!("approve Bash: {command}"))
                    .await;
                desk.serving = tokio::spawn(super::super::session_choice::follow(
                    Arc::downgrade(&desk.rig.shared),
                    ProviderKind::Claude,
                ));
                if !clicked {
                    let card = tokio::select! {
                        card = desk.renewed(1, &old) => card,
                        _ = hook.wait() => panic!("hook exited before the original card was restored"),
                    };
                    if unanswered {
                        tokio::time::sleep(std::time::Duration::from_millis(5100)).await;
                        assert!(hook.try_wait().unwrap().is_none());
                        assert_eq!(buttons(&desk.shown(1).await), buttons(&card));
                        desk.hook("Stop", "", None, json!({})).await;
                        desk.closed_with(
                            1,
                            "카드 대기가 끝났어요. 창이 남아 있으면 터미널에서 답해 주세요.",
                        )
                        .await;
                    } else {
                        assert!(card.to_string().contains("attachment://command.txt"));
                        assert_eq!(
                            desk.discord.lock().unwrap().upload.as_ref().unwrap().1,
                            format!("Bash\n{command}")
                        );
                        assert!(!desk.press(1, &old, 0).await);
                        assert!(desk.press(1, &card, 1).await);
                        assert!(!desk.press(1, &card, 0).await);
                        desk.closed_with(1, "attachment://command.txt").await;
                    }
                }
            }
            let output = await_within(hook.wait_with_output(), WAIT_CAP)
                .await
                .unwrap();
            assert!(output.status.success());
            let stdout = String::from_utf8(output.stdout).unwrap();
            let expected = if stopped || forged || unanswered {
                json!({})
            } else {
                json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny"}}})
            };
            assert!(
                stdout
                    .lines()
                    .any(|line| line.ends_with(&expected.to_string())),
                "{stdout}"
            );
            assert_eq!(desk.posts(), 1);
            assert!(desk.keys().is_empty());
            assert!(!stdout.contains("allow"));
            server.abort();
        });
    }
}

#[cfg(unix)]
#[test]
fn answered_hook_leaves_one_card_until_the_next_permission_pg() {
    use crate::services::session_host::HostKind;
    use std::time::Duration;
    for (kind, id, parent, pick) in [
        (HostKind::HerdrCore, 86_030_077, None, 0),
        (HostKind::Rex, 86_030_078, Some(86_030_079), 1),
    ] {
        on_desk(kind, (id, parent), async |desk| {
            let input = json!({"tool_input":{"command":"rm build.out"}});
            let hook = desk.permission("Bash", input);
            let card = desk.shown(1).await;
            desk.ask("permission", "approve Bash: rm build.out").await;
            assert!(desk.press(1, &card, pick).await);
            let reply = await_within(hook, WAIT_CAP).await.unwrap();
            assert_eq!(
                reply["hookSpecificOutput"]["decision"]["behavior"],
                ["allow", "deny"][pick]
            );
            desk.closed_with(1, "접수").await;
            if parent.is_some() {
                desk.restart(|_| {}).await;
            } else {
                desk.tick().await;
            }
            let extra =
                tokio::time::timeout(Duration::from_secs(1), desk.card(Method::POST, 2, ""));
            let _ = await_within(extra, WAIT_CAP).await;
            assert_eq!(desk.posts(), 1);
            desk.ask("permission", "approve Bash: printf next").await;
            assert!(buttons(&desk.shown(2).await).is_empty());
            assert_eq!(desk.posts(), 2);
            assert!(desk.keys().is_empty());
        });
    }
}

#[cfg(unix)]
#[test]
fn a_permission_window_is_one_card_that_allows_once_or_refuses_pg() {
    use crate::services::session_host::HostKind;
    for (kind, id) in [
        (HostKind::HerdrCore, 86_030_001),
        (HostKind::Rex, 86_030_002),
    ] {
        on_desk(kind, (id, None), async |desk| {
            let command = concat!(
                r#"rm -- "/Users/alice/a b" /home/replace_me/project @scope https://example.invalid/ "#,
                r#"src/services/discord/session_choice ./target/debug/build/agentdesk-cache "#,
                r#"/Users/alice/.adk/wt/rvtmp-rv-i12631-stop-buttons-945ff9e "#,
                r#"/tmp/a65c8795-7549-4337-88d7-3ab8e7d9c14f /Users/alice/my\ dir "#,
                r#"C:\Users\replace_me\work C:/Users/replace_me/more /home/replace_me /Users/alice"#
            );
            let input = json!({"tool_input":{"command":command,"description":"작업 파일 정리"},
                    "permission_reason":"Cannot parse this shell command to rule out dangerous deletions."});
            let first = desk.permission("Bash", input.clone());
            let card = desk.shown(1).await;
            let shown = card.to_string();
            assert!(
                shown.contains("rm -- \\\"~/a b\\\" ~/project @scope"),
                "{card}"
            );
            assert!(shown.contains("https://example.invalid/"));
            assert!(shown.contains(
                "src/services/discord/session_choice ./target/debug/build/agentdesk-cache"
            ));
            assert!(shown.contains("~/.adk/wt/rvtmp-rv-i12631-stop-buttons-945ff9e"));
            assert!(shown.contains(
                r#"/tmp/a65c8795-7549-4337-88d7-3ab8e7d9c14f ~/my\\ dir ~\\work ~/more ~ ~"#
            ));
            assert!(!shown.contains("alice") && !shown.contains("replace_me"));
            assert!(shown.contains("작업 파일 정리") && shown.contains("위험한 삭제"));
            assert!(shown.contains("홈 폴더 이름 8곳"));
            assert_eq!(
                buttons(&card).into_iter().map(|b| b.0).collect::<Vec<_>>(),
                ["이번 한 번 허용", "거절"]
            );
            let second = desk.permission("Bash", input.clone());
            assert!(desk.press(1, &card, 0).await);
            assert!(!desk.press(1, &card, 1).await);
            assert_eq!(
                first.await.unwrap()["hookSpecificOutput"]["decision"],
                json!({"behavior":"allow"})
            );
            let next = desk.shown(2).await;
            assert!(!desk.press(2, &card, 0).await);
            assert!(!second.is_finished());
            second.abort();
            let _ = second.await;
            desk.closed_with(
                2,
                "창을 더 확인할 수 없어 닫았어요. 터미널에서 답해 주세요.",
            )
            .await;
            let third = desk.permission("Bash", input);
            let last = desk.shown(3).await;
            assert!(!desk.press(2, &next, 0).await);
            assert!(desk.press(3, &last, 1).await);
            assert_eq!(
                third.await.unwrap()["hookSpecificOutput"]["decision"],
                json!({"behavior":"deny"})
            );
            assert!(desk.keys().is_empty());
            assert_eq!(desk.posts(), 3);
            let calls = desk.core.world().calls.clone();
            let reads = |call: &String| call.contains("read") || call.contains("screen");
            assert!(!calls.iter().any(reads), "{calls:?}");
        });
    }
}

#[cfg(unix)]
#[test]
fn codex_thread_question_after_done_accepts_one_click_and_retires_on_text_pg() {
    use super::super::adk_session::build_namespaced_session_key;
    use super::super::terminal::relay_observed_prompt;
    use super::super::watch::activity::tests::settled_reason;
    use super::super::watch::supervisor::tests::LiveSupervisor;
    use crate::services::session_host::{HostKind, thread_host};
    use crate::services::{tui_prompt_dedupe as dedupe, turn_host};
    use std::io::Write;
    for (id, kind) in [
        (86_031_414, HostKind::HerdrCore),
        (86_031_416, HostKind::Rex),
    ] {
        provider_desk(
            Some(ProviderKind::Codex),
            kind,
            (id, Some(id - 1)),
            false,
            async |desk| {
                let core = desk.core;
                let shared = desk.rig.shared.clone();
                let provider = &shared.provider;
                let name = provider.build_tmux_session_name(&format!("s1e-{id}"));
                let key = build_namespaced_session_key(&shared.token_hash, provider, &name);
                turn_host::for_turn(Some(desk.rig.pool()), provider, id, Some(&key)).await;
                dedupe::register_tmux_channel(&name, id);
                let observed = |event: &str, steer_echo| dedupe::ObservedTuiPrompt {
                    provider: "codex".into(),
                    tmux_session_name: name.clone(),
                    prompt: core.world().sessions[0].typed.last().unwrap().clone(),
                    source_event_id: Some(event.into()),
                    observed_at: chrono::Utc::now(),
                    ssh_direct_observation_generation:
                        dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
                    hook_prompt_id: None,
                    native_turn_id: Some(event.into()),
                    steer_echo,
                    hosted_source: None,
                };
                let path = desk.rig.root.path().join("parent.jsonl");
                let append = |record: Value| {
                    writeln!(
                        std::fs::OpenOptions::new()
                            .append(true)
                            .open(&path)
                            .unwrap(),
                        "{record}"
                    )
                    .unwrap()
                };
                let ask = |turn: &str| {
                    append(
                        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}}),
                    );
                    append(
                        json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","delivery":"async","phase":"final_answer","id":format!("call_{turn}"),"questions":[{"title":"Color?","options":["Red","Blue"]}]}}}),
                    );
                };
                let sleep = |turn: &str| {
                    append(
                        json!({"type":"response_item","payload":{"type":"function_call",
                        "id":format!("fn_{turn}"),"name":"sleep","call_id":format!("sleep_{turn}"),"arguments":"{}"}}),
                    );
                    core.world().sessions[0].report("working");
                };
                let done = |turn: &str| {
                    append(
                        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn}}),
                    );
                    core.world().sessions[0].report("done");
                };
                let text = || {
                    append(
                        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Blue"}]}}),
                    )
                };
                let supervisor = LiveSupervisor::new(shared.clone(), ProviderKind::Codex, id);
                let mut now = tokio::time::Instant::now();
                let mut tick = async || {
                    settled_reason(&shared, &ProviderKind::Codex, id).await;
                    supervisor.tick_at(now).await;
                    now += LiveSupervisor::SUPERVISOR_TICK;
                };
                let mut sent = Vec::new();
                for (n, working, next) in [
                    (1_u64, true, "working"),
                    (2, true, "text"),
                    (3, true, "done"),
                    (4, false, "idle"),
                    (5, false, "text"),
                    (6, true, "restart"),
                ] {
                    let turn = &n.to_string();
                    ask(turn);
                    if working {
                        sleep(turn);
                    } else {
                        done(turn);
                    }
                    tick().await;
                    let mut card = desk.card(Method::PATCH, n, "Color?").await;
                    desk.answerable(n).await;
                    let labels: Vec<_> = buttons(&card).into_iter().map(|b| b.0).collect();
                    assert_eq!(labels, ["1. Red", "2. Blue"]);
                    match next {
                        "done" => done(turn),
                        "restart" => desk.relaunch(|_| {}).await,
                        "idle" => desk.core.world().sessions[0].report("idle"),
                        "text" => text(),
                        _ => {}
                    }
                    tick().await;
                    if next == "restart" {
                        let renewed = desk.renewed(n, &card).await;
                        assert!(!desk.press(n, &card, 0).await);
                        card = renewed;
                    }
                    if next == "text" {
                        desk.disabled(n).await;
                    } else {
                        let (a, b) = tokio::join!(desk.press(n, &card, 1), desk.press(n, &card, 1));
                        assert_ne!(a, b);
                        desk.closed_with(n, "<@77>: ‘Blue’ 답을 접수했어요.").await;
                        let before = desk.posts();
                        relay_observed_prompt(&shared, observed(turn, working)).await;
                        assert_eq!(desk.posts(), before, "Discord answer echoed for {kind:?}");
                        sent.push("Blue");
                        text();
                    }
                    assert!(!desk.press(n, &card, 0).await);
                    assert_eq!(desk.core.world().sessions[0].typed, sent);
                    if working && next != "done" {
                        done(turn);
                    }
                }
                assert_eq!(desk.keys(), ["enter"; 4]);
                append(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"c"}}));
                let options = ["Red", "Blue", "Green", "Gold", "Pink", "Gray"]
                    .map(|label| json!({"label":label}));
                let args = json!({"questions":[{"question":"Choose one","options":options}]});
                append(
                    json!({"type":"response_item","payload":{"type":"function_call","call_id":"c",
                "name":"request_user_input","arguments":args.to_string()}}),
                );
                desk.core.world().sessions[0].ask("question", "");
                tick().await;
                let sync = desk.card(Method::PATCH, 7, "Choose one").await;
                desk.answerable(7).await;
                let labels: Vec<_> = buttons(&sync).into_iter().map(|b| b.0).collect();
                let expected = [
                    "1. Red", "2. Blue", "3. Green", "4. Gold", "5. Pink", "6. Gray",
                ];
                assert_eq!(labels, expected);
                assert!(desk.press(7, &sync, 5).await);
                desk.disabled(7).await;
                assert!(desk.keys().ends_with(&["6".into(), "enter".into()]));
                let before = desk.posts();
                relay_observed_prompt(&shared, observed("typed", false)).await;
                thread_host::record_judged(id, provider, None);
                assert_eq!(desk.posts(), before + 1);
                let calls = desk.sent.borrow();
                let post = calls
                    .iter()
                    .rev()
                    .find(|(how, ..)| *how == Method::POST)
                    .unwrap();
                let body = post.2["content"].as_str().unwrap();
                assert!(
                    body.contains("tui direct input") && body.contains("Blue"),
                    "{body}"
                );
            },
        );
    }
}

#[cfg(unix)]
fn survey_answers_once_in_one_card() {
    use crate::services::claude_tui::hook_server;
    use crate::services::session_host::HostKind;
    use axum::response::IntoResponse;
    use tower::ServiceExt;
    let tool = "AskUserQuestion";
    let answered = |out: &std::process::Output| {
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let found = text.lines().filter_map(|line| {
            let reply: Value = serde_json::from_str(&line[line.find('{')?..]).ok()?;
            let decision = &reply["hookSpecificOutput"]["decision"];
            let input = decision["updatedInput"].clone();
            (decision["behavior"] == "allow").then_some(input)
        });
        found.collect::<Vec<_>>()
    };
    for (kind, id, parent) in [
        (HostKind::Rex, 86_030_004, None),
        (HostKind::HerdrCore, 86_030_005, Some(86_030_006)),
    ] {
        on_desk(kind, (id, parent), async |desk| {
            let (cut, gone, back) = (
                Arc::new(Notify::new()),
                Arc::new(Notify::new()),
                Arc::new(Notify::new()),
            );
            let gates = (cut.clone(), gone.clone(), back.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
                let (cut, gone, back) = gates.clone();
                async move {
                    let state = hook_server::HookServerState::new();
                    let router = hook_server::hook_receiver_router_with_state(state);
                    tokio::select! {
                        _ = cut.notified() => {
                            gone.notify_one();
                            back.notified().await;
                            Code::SERVICE_UNAVAILABLE.into_response()
                        },
                        response = router.oneshot(req) => response.unwrap(),
                    }
                }
            });
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let mut asked = json!({"prompt_id":"turn","tool_name":tool,"tool_input":{"questions":[
                {"question":"Ship it?","header":"Ship","multiSelect":false,
                    "options":[{"label":"allow"},{"label":"deny"}]},
                {"question":"Which parts?","header":"Parts","multiSelect":true,
                    "options":[{"label":"Server"},{"label":"Docs"},{"label":"Tests"}]}]}});
            if parent.is_some() {
                asked["tool_use_id"] = json!("q1");
            }
            desk.hook("PreToolUse", tool, Some("q1"), asked.clone())
                .await;
            let mut hook = permission_hook(desk, endpoint.clone(), &asked, None).await;
            let first = tokio::select! {
                card = desk.shown(1) => card,
                _ = hook.wait() => panic!("the question left without waiting for its card"),
            };
            let labels: Vec<_> = buttons(&first).into_iter().map(|b| b.0).collect();
            assert_eq!(labels, ["1. allow", "2. deny", "직접 쓰기"]);
            assert!(!desk.press_as((78, false), 1, &first, 1).await);
            if parent.is_some() {
                use crate::services::chat::questions::{Input, Press, accept::app_answer};
                let token = format!("{}-1", desk.nonce);
                let revision = buttons(&first)[1].1.split(':').nth(3).unwrap().parse();
                let revision = revision.unwrap();
                let press = |request| Press {
                    card: &token,
                    request,
                    channel: id,
                    revision,
                    component: "1",
                    input: Input::Button,
                };
                let access = || {
                    let at = crate::domain::ids::ChannelId::new(id);
                    desk.rig.shared.choice_access(at).unwrap()
                };
                let taken = app_answer(desk.rig.pool(), access(), 77, press("app-1")).await;
                assert!(matches!(taken, Ok(true)));
                let again = app_answer(desk.rig.pool(), access(), 77, press("app-2")).await;
                assert!(again.is_err());
            } else {
                let (a, b) = tokio::join!(desk.press(1, &first, 1), desk.press(1, &first, 1));
                assert_ne!(a, b);
            }
            let second = desk.renewed(1, &first).await;
            assert!(second.to_string().contains("Which parts?"), "{second}");
            assert!(!desk.press(1, &first, 0).await);
            assert!(hook.try_wait().unwrap().is_none());

            if parent.is_some() {
                desk.stop().await;
            }
            cut.notify_one();
            await_within(gone.notified(), WAIT_CAP).await;
            if parent.is_some() {
                use crate::services::chat::questions::record::Row;
                let pool = desk.rig.pool();
                let mut row = Row::load(pool, &desk.nonce).await.unwrap().unwrap();
                let rehashed = |kept: &mut Option<_>| {
                    let mut old = serde_json::to_value(kept.as_ref().unwrap()).unwrap();
                    old[2]["input"] = json!(old[2]["input"].as_u64().unwrap() ^ 1);
                    *kept = Some(serde_json::from_value(old).unwrap());
                };
                let saved = row.change(pool, |card| rehashed(&mut card.prompt.kept));
                assert!(saved.await.unwrap());
                desk.serving = tokio::spawn(super::super::session_choice::follow(
                    Arc::downgrade(&desk.rig.shared),
                    ProviderKind::Claude,
                ));
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            back.notify_one();
            let again = desk.renewed(1, &second).await;
            assert!(again.to_string().contains("Which parts?"), "{again}");
            assert!(!desk.choose(1, &second, &["0"]).await);

            let left = match parent {
                Some(_) => "answer: Which parts? (Server · Docs · Tests)",
                None => "answer: Ship it? (allow · deny)",
            };
            desk.ask("question", left).await;
            let rival = permission_hook(desk, endpoint.clone(), &asked, None).await;
            assert!(!desk.choose(1, &again, &["0", "0"]).await);
            assert!(!desk.choose(1, &again, &["3"]).await);
            assert!(desk.choose(1, &again, &["0", "2"]).await);
            assert!(!desk.choose(1, &again, &["1"]).await);
            let sent = await_within(hook.wait_with_output(), WAIT_CAP).await;
            let mut expected = asked["tool_input"].clone();
            expected["answers"] = json!({"Ship it?":"deny","Which parts?":"Server, Tests"});
            assert_eq!(answered(&sent.unwrap()), [expected]);
            let rival = await_within(rival.wait_with_output(), WAIT_CAP).await;
            assert_eq!(answered(&rival.unwrap()), [Value::Null; 0]);
            desk.closed_with(1, "접수").await;
            desk.hook("PostToolUse", tool, Some("q1"), asked).await;
            let second = std::time::Duration::from_secs(1);
            let extra = tokio::time::timeout(second, desk.card(Method::POST, 2, ""));
            let _ = await_within(extra, WAIT_CAP).await;
            assert_eq!(desk.posts(), 1);
            desk.core.world().sessions[0].report("working");
            desk.tick().await;

            let mut clash = json!({"prompt_id":"turn","tool_name":tool,"tool_input":{"questions":[
                {"question":"Which set?","multiSelect":true,
                    "options":[{"label":"A"},{"label":"B"},{"label":"A, B"}]}]}});
            desk.hook("PreToolUse", tool, Some("q0"), clash.clone())
                .await;
            let refused = permission_hook(desk, endpoint.clone(), &clash, None).await;
            let refused = await_within(refused.wait_with_output(), WAIT_CAP).await;
            assert_eq!(answered(&refused.unwrap()), [Value::Null; 0]);
            desk.hook("PostToolUse", tool, Some("q0"), clash.take())
                .await;

            let mut child = json!({"agent_id":"child","agent_type":"Review","prompt_id":"turn",
                "tool_name":tool,"tool_input":{"questions":[
                    {"question":"Which color?","multiSelect":true,
                        "options":[{"label":"A"},{"label":"B"},{"label":"A, A, B"}]}]}});
            desk.hook("PreToolUse", tool, Some("q2"), child.clone())
                .await;
            let root = {
                let mut root = child.clone();
                root.as_object_mut().unwrap().remove("agent_id");
                root["tool_input"]["questions"][0] = json!({"question":"Which size?",
                    "options":[{"label":"Red"},{"label":"Blue"}]});
                root
            };
            desk.hook("PreToolUse", tool, Some("q3"), root.clone())
                .await;
            let mut asks = root.clone();
            if parent.is_none() {
                asks.as_object_mut().unwrap().remove("prompt_id");
            }
            let early = permission_hook(desk, endpoint.clone(), &asks, None).await;
            let card = desk.shown(2).await;
            assert!(card.to_string().contains("Which size?"), "{card}");
            let other = permission_hook(desk, endpoint.clone(), &child, None).await;
            if parent.is_none() {
                let mut next = root.clone();
                next["prompt_id"] = json!("next");
                next["tool_input"]["questions"][0]["question"] = json!("Next size?");
                desk.hook("PreToolUse", tool, Some("q4"), next).await;
            } else {
                desk.hook("PostToolUse", tool, Some("q3"), root.clone())
                    .await;
            }
            let early = await_within(early.wait_with_output(), WAIT_CAP).await;
            assert_eq!(answered(&early.unwrap()), [Value::Null; 0]);
            desk.disabled(2).await;
            assert!(!desk.press(2, &card, 0).await);
            if parent.is_some() {
                asks["tool_use_id"] = json!("q3");
                let late = permission_hook(desk, endpoint.clone(), &asks, None).await;
                let late = await_within(late.wait_with_output(), WAIT_CAP).await;
                assert_eq!(answered(&late.unwrap()), [Value::Null; 0]);
            }
            let card = desk.shown(3).await;
            assert!(card.to_string().contains("Which color?"), "{card}");
            assert!(desk.choose(3, &card, &["2"]).await);
            let other = await_within(other.wait_with_output(), WAIT_CAP).await;
            child["tool_input"]["answers"] = json!({"Which color?":"A, A, B"});
            assert_eq!(answered(&other.unwrap()), [child["tool_input"].take()]);

            let taken = "이미 답했거나 닫힌 선택이에요.";
            let long = "답이 길어 보내지 않았어요. 카드에서 더 짧게 적어 주세요.";
            let next = "답을 골랐어요. 카드에서 다음 질문에 답해 주세요.";
            let sending = "답을 전달하는 중이에요. 결과는 카드에 표시할게요.";
            let text = " 첫 줄 \"Main\", 'Next'\n둘째 줄, {\"written\":1} ";
            let mut open = json!({"prompt_id":"turn","tool_name":tool,"tool_input":{"questions":[
                {"question":"Which name?","options":[{"label":"Main"},{"label":"Next"}]},
                {"question":"Which notes?","multiSelect":true,
                    "options":[{"label":"Short"},{"label":"Long"}]}]}});
            desk.hook("PreToolUse", tool, Some("q5"), open.clone())
                .await;
            let hook = permission_hook(desk, endpoint.clone(), &open, None).await;
            let first = desk.shown(4).await;
            let old = desk.write((77, true), 4, &first, "Main").await;
            assert_eq!(old, taken);
            desk.write((78, false), 4, &first, "Main").await;
            let huge = "가".repeat(1400);
            assert_eq!(desk.write((77, false), 4, &first, &huge).await, long);
            assert_eq!(controls(&desk.shown(4).await), controls(&first));
            let name = if parent.is_some() {
                let wide = "나".repeat(900);
                assert_eq!(desk.write((77, false), 4, &first, &wide).await, next);
                wide
            } else {
                assert_eq!(desk.write((77, false), 4, &first, "Main").await, next);
                "Main".to_owned()
            };
            let stale = desk.write((77, false), 4, &first, "late").await;
            assert_eq!(stale, taken);
            let second = desk.renewed(4, &first).await;
            desk.stop().await;
            cut.notify_one();
            await_within(gone.notified(), WAIT_CAP).await;
            desk.serving = tokio::spawn(super::super::session_choice::follow(
                Arc::downgrade(&desk.rig.shared),
                ProviderKind::Claude,
            ));
            back.notify_one();
            let again = desk.renewed(4, &second).await;
            assert!(again.to_string().contains("Which notes?"), "{again}");
            let notes = if parent.is_some() {
                let over = "다".repeat(900);
                assert_eq!(desk.write((77, false), 4, &again, &over).await, long);
                assert_eq!(desk.write((77, false), 4, &again, text).await, sending);
                text
            } else {
                assert!(desk.choose(4, &again, &["0", "1"]).await);
                "Short, Long"
            };
            assert_eq!(desk.write((77, false), 4, &again, "twice").await, taken);
            let sent = await_within(hook.wait_with_output(), WAIT_CAP).await;
            open["tool_input"]["answers"] = json!({"Which name?":name,"Which notes?":notes});
            assert_eq!(answered(&sent.unwrap()), [open["tool_input"].clone()]);
            desk.closed_with(4, "접수").await;
            desk.hook("PostToolUse", tool, Some("q5"), open.take())
                .await;

            let mut plain = json!({"prompt_id":"turn","tool_input":{"questions":[
                {"question":"Which relay?","options":[{"label":"Old"},{"label":"New"}]}]}});
            desk.hook("PreToolUse", tool, Some("q6"), plain.clone())
                .await;
            let hook = desk.permission(tool, plain.clone());
            let card = desk.shown(5).await;
            let labels: Vec<_> = buttons(&card).into_iter().map(|b| b.0).collect();
            assert_eq!(labels, ["1. Old", "2. New"]);
            assert!(desk.press(5, &card, 0).await);
            plain["tool_input"]["answers"] = json!({"Which relay?":"Old"});
            let reply = await_within(hook, WAIT_CAP).await.unwrap();
            let decision = &reply["hookSpecificOutput"]["decision"];
            assert_eq!(decision["updatedInput"], plain["tool_input"]);
            desk.hook("PostToolUse", tool, Some("q6"), plain.take())
                .await;

            let mut single = json!({"prompt_id":"turn","tool_name":tool,"tool_input":{"questions":[
                {"question":"Which title?","options":[{"label":"Plain"}]}]}});
            desk.hook("PreToolUse", tool, Some("q7"), single.clone())
                .await;
            let hook = permission_hook(desk, endpoint, &single, None).await;
            let card = desk.shown(6).await;
            assert_eq!(desk.write((77, false), 6, &card, text).await, sending);
            let sent = await_within(hook.wait_with_output(), WAIT_CAP).await;
            single["tool_input"]["answers"] = json!({"Which title?":text});
            assert_eq!(answered(&sent.unwrap()), [single["tool_input"].take()]);
            assert!(desk.keys().is_empty());
            server.abort();
        });
    }
}

#[cfg(unix)]
#[test]
fn a_question_card_gains_its_real_options_when_the_details_arrive_pg() {
    if relayed_permission() {
        return;
    }
    survey_answers_once_in_one_card();
    let kind = crate::services::session_host::HostKind::Rex;
    on_desk(kind, (86_030_003, None), async |desk| {
        let tool = "AskUserQuestion";
        let input = json!({"questions":[{"question":"What about the token: don't rotate?","header":"Color",
            "multiSelect":false,"options":[
                {"label":"Basic plan","description":"warm"},{"label":"/Users/alice/project","description":"cool"}]}]});
        let asked = json!({"tool_input":input});
        desk.hook("PreToolUse", tool, Some("q1"), asked.clone())
            .await;
        desk.ask(
            "question",
            "answer: What about the token: don't rotate? (Basic plan · /Users/alice/project)",
        )
        .await;
        let bare = desk.card(Method::POST, 1, "Claude 질문").await;
        assert!(
            bare.to_string()
                .contains("터미널에서 질문을 확인하고 답해 주세요."),
            "{bare}"
        );
        assert!(buttons(&bare).is_empty());
        desk.answerable(1).await;
        desk.hook("PermissionRequest", tool, None, asked.clone())
            .await;
        let full = desk.card(Method::PATCH, 1, "1. Basic plan").await;
        assert!(full.to_string().contains("rotate?"));
        assert!(!full.to_string().contains("alice"));
        let labels: Vec<_> = buttons(&full).into_iter().map(|it| it.0).collect();
        assert_eq!(labels, ["1. Basic plan", "2. ~/project"]);
        desk.answerable(1).await;
        assert!(desk.press(1, &full, 1).await);
        await_within(desk.keyed.notified(), WAIT_CAP).await;
        let mut answered = asked;
        answered["tool_response"] =
            json!({"answers":{"What about the token: don't rotate?":"/Users/alice/project"}});
        desk.hook("PostToolUse", tool, Some("q1"), answered).await;
        desk.closed_with(1, "<@77>: 2. ~/project").await;
        assert_eq!(desk.keys(), ["2"]);

        desk.tick().await;
        desk.bash("t1", "make").await;
        desk.bash("t2", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let twins = desk.card(Method::POST, 2, "!stop").await;
        assert!(buttons(&twins).is_empty());
        assert_eq!(desk.posts(), 2);
    });
}

#[cfg(unix)]
#[test]
fn background_subagent_choices_keep_names_and_exact_calls_after_root_stop_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_025, Some(86_030_026)), async |desk| {
        let bash = json!({"agent_id":"child-a","agent_type":"Explore\u{200b}","tool_input":{"command":"make"}});
        desk.hook("PreToolUse", "Bash", Some("a1"), bash.clone())
            .await;
        let hook = desk.permission("Bash", bash);
        let question = json!({"agent_id":"child-b","agent_type":"Review","tool_input":{"questions":[{"question":"Which color?","header":"Color","multiSelect":false,"options":[{"label":"Red","description":"warm"},{"label":"Blue","description":"cool"}]}]}});
        desk.hook(
            "PreToolUse",
            "AskUserQuestion",
            Some("b1"),
            question.clone(),
        )
        .await;
        desk.hook(
            "PermissionRequest",
            "AskUserQuestion",
            None,
            question.clone(),
        )
        .await;

        desk.hook("Stop", "", None, json!({})).await;
        let card = desk.shown(1).await;
        assert!(card.to_string().contains("Explore"), "{card}");
        assert!(card.to_string().contains("make"), "{card}");
        assert_eq!(
            buttons(&card).into_iter().map(|b| b.0).collect::<Vec<_>>(),
            ["이번 한 번 허용", "거절"]
        );
        assert!(desk.press(1, &card, 1).await);
        assert!(!desk.press(1, &card, 1).await);
        assert_eq!(
            hook.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
            "deny"
        );
        desk.closed_with(1, "거절").await;
        assert!(desk.keys().is_empty());

        desk.tick().await;
        desk.ask("question", "answer: Which color? (Red · Blue)")
            .await;
        let card = desk.shown(2).await;
        assert!(
            card.to_string()
                .contains("Claude의 하위 에이전트 Review · 질문"),
            "{card}"
        );
        assert_eq!(
            buttons(&card).into_iter().map(|b| b.0).collect::<Vec<_>>(),
            ["1. Red", "2. Blue"]
        );
        assert!(desk.press(2, &card, 1).await);
        await_within(desk.keyed.notified(), WAIT_CAP).await;
        let mut answered = question;
        answered["tool_response"] = json!({"answers":{"Which color?":"Blue"}});
        desk.hook("PostToolUse", "AskUserQuestion", Some("b1"), answered)
            .await;
        desk.closed_with(2, "<@77>: 2. Blue").await;
        assert_eq!(desk.keys(), ["2"]);
    });
}

#[cfg(unix)]
#[test]
fn dashboard_script_permission_shows_the_entire_request_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_032_631, Some(86_032_632)), async |desk| {
        let command = r###"cd ~/.adk/lane-runs/wt/dash-audit/dashboard; python3 - <<'E'
import pathlib
def sub(f,pairs):
    p=pathlib.Path(f); t=p.read_text()
    for a,b in pairs:
        assert t.count(a)==1,(f,t.count(a),a[:70]); t=t.replace(a,b)
    p.write_text(t)
sub('src/components/stats/statsModel.ts',[('export function formatCurrency(value: number): string {\n','export function formatCurrency(value: number): string {\n  if (value === 0) return "$0";\n')])
sub('src/contexts/WorkspaceContext.test.tsx',[('''  it("retries a missing session list without a toast''','''  it("reads agents and sessions again when the server asks for a resync", async () => {
    const working = { ...session, status: "turn_active" } as DispatchedSession;
    vi.mocked(getAgents).mockReset().mockResolvedValue([{ id: "ada", name: "Ada", status: "idle" } as Agent]);
    vi.mocked(getDispatchedSessions).mockReset().mockResolvedValue([]);
    let workspace!: ReturnType<typeof useWorkspace>;
    const Probe = () => { workspace = useWorkspace(); return null; };
    container = document.createElement("div");
    root = createRoot(container);
    await act(async () => root.render(
      <WorkspaceProvider initialAgents={[{ id: "ada", name: "Ada", status: "working" } as Agent]} initialSessions={[working]} pushNotification={() => {}}><Probe /></WorkspaceProvider>,
    ));
    expect(workspace.sessions).toHaveLength(1);
    await act(async () => { window.dispatchEvent(new CustomEvent("pcd-ws-event", { detail: { type: "dashboard_resync", payload: { reason: "history_gap" } } })); });
    expect(workspace.sessions).toEqual([]);
    expect(workspace.agents[0].status).toBe("idle");
  });

  it("retries a missing session list without a toast''')])
sub('src/api/client.test.ts',[('''describe("global API error reporting", () => {
''','''describe("global API error reporting", () => {
  it("throws the last error when a retry fails differently", async () => {
    vi.stubGlobal("fetch", vi.fn()
      .mockResolvedValueOnce(mockErrorResponse(500, { error: "boom" }))
      .mockResolvedValueOnce(mockErrorResponse(404, { error: "gone" })));
    await expect(request("/api/retried", { maxRetries: 1, suppressErrorToast: true }, z.object({ ok: z.boolean() })))
      .rejects.toMatchObject({ status: 404, message: "gone" });
  });

''')])
sub('src/components/agent-manager/auditRegressions.test.tsx',[('''it("lists a create dry-run conflict instead of failing to render", async () => {
  mocks.setup.mockResolvedValue({ ok: false, dry_run: true, errors: [{ step: "prompt", message: "template not found", kind: "conflict" }] });
''','''it("lists a create dry-run conflict, drops it after an edit and retries only the preview", async () => {
  mocks.setup.mockResolvedValue({ ok: false, dry_run: true, errors: [{ step: "prompt", message: "template not found", kind: "conflict" }] });
'''),
('''  expect([...wizard().querySelectorAll("li")].map((li) => li.textContent)).toContain("template not found");
});
''','''  const listed = () => [...wizard().querySelectorAll("li")].map((li) => li.textContent);
  expect(listed()).toContain("template not found");
  for (let step = 1; step < STEPS_AFTER_CHANNEL; step += 1) await click("이전");
  await type(wizard().querySelector<HTMLInputElement>("input")!, "123456789012345679");
  for (let step = 1; step < STEPS_AFTER_CHANNEL; step += 1) await click("다음");
  expect(listed()).not.toContain("template not found");
  mocks.setup.mockReset().mockRejectedValue(new Error("offline"));
  await click("미리 보기");
  await click("다시 하기");
  expect(mocks.setup.mock.calls.map(([body]) => body.dry_run)).toEqual([true, true]);
});
'''),
('''  for (let step = 1; step < 5; step += 1) await click("다음");
  await click("미리 보기");
  const listed''','''  for (let step = 1; step < STEPS_AFTER_CHANNEL; step += 1) await click("다음");
  await click("미리 보기");
  const listed''')])
sub('src/components/onboarding/OnboardingWizardActions.test.tsx',[('''it("uses ASCII parts of a mixed-language''','''it("gives a custom agent an ID no other agent has", async () => {
  const setAgents = vi.fn();
  const agents = ["agent-1", "agent-3"].map((id) => ({ id, name: id, description: "", prompt: "", custom: true }));
  await render({ agents, customName: "요리사", setAgents });
  await act(async () => { actions.addCustomAgent(); });
  expect(setAgents.mock.calls[0][0](agents).map((agent: { id: string }) => agent.id)).toEqual(["agent-1", "agent-3", "agent-3-2"]);
});

it("uses ASCII parts of a mixed-language''')])
sub('src/components/settings/SettingsConnectionsModel.test.ts',[('''  it("aggregates identical degraded labels''','''  it("hides only the provider reasons a metric row already shows", () => {
    const rows = buildConnectionSignalRows({
      status: "unhealthy",
      deferred_hooks: 50,
      providers: [{ name: "claude", connected: false }],
      degraded_reasons: ["provider:claude:disconnected", "provider:claude:deferred_hooks_backlog:50", "provider:codex:native_boot_refused"],
    } as HealthResponse, true);
    expect(rows.map((row) => row.rawKey).sort()).toEqual(["deferred_hooks", "provider:codex:native_boot_refused", "provider_disconnects"]);
  });

  it("aggregates identical degraded labels''')])
sub('src/kit/pro/breakdown-chart.test.tsx',[('''  it("does not suppress focus outlines''','''  it("shows an unsegmented measure as one formatted total", async () => {
    const cost: BreakdownMeasure = { id: "cost", label: "Cost", field: "tokens", segmented: false, format: (value) => `$${value.toFixed(2)}` };
    await act(async () => { root.render(<BreakdownChart records={RECORDS} dimensions={DIMENSIONS} measures={[cost]} title="Cost" />); });
    expect(container.querySelector("button[data-breakdown-target]")?.getAttribute("aria-label")).toContain("$120.00");
    expect(container.querySelector(".aui-breakdown-chart-legend")).toBeNull();
    expect(container.querySelectorAll("thead th")).toHaveLength(2);
  });

  it("does not suppress focus outlines''')])
p=pathlib.Path('src/components/agent-manager/auditRegressions.test.tsx'); t=p.read_text()
t=t.replace('it("lists a create dry-run conflict, drops','const STEPS_AFTER_CHANNEL = 5;\n\nit("lists a create dry-run conflict, drops',1); p.write_text(t)
E
(npx tsc --noEmit -p tsconfig.json 2>&1 | head -20; echo tsc done) & (npx eslint src 2>&1 | tail -12; echo eslint done) & (NODE_OPTIONS=--no-experimental-webstorage node node_modules/vitest/vitest.mjs run src/contexts src/api/client.test.ts src/components/agent-manager src/components/onboarding src/components/settings src/components/stats src/kit tests 2>&1 | /usr/bin/grep -vE '^ ✓|^$' | tail -60) & wait"###;
        let clear: &[&str] = &["***"];
        let hidden: &[&str] = &["violet", "acorn"];
        let unchanged = |text: &'static str| (text, text, clear);
        let cases: &[(&str, &str, &[&str])] = &[
            (
                r#"curl -H "Bearer {value}""#,
                r#"curl -H "Bearer ***""#,
                hidden,
            ),
            (
                r#"curl -d '{"auth":"Bearer 1|{value}","action":"delete","target":"production"}'"#,
                r#"curl -d '{"auth":"Bearer ***","action":"delete","target":"production"}'"#,
                hidden,
            ),
            (command, command, &[]),
            unchanged("Which token refresh strategy?"),
            unchanged("1. Rotate / 2. Keep"),
            unchanged("Which auth: OAuth or API key?"),
            unchanged("1. Basic plan"),
            unchanged(r#"grep -q "Bearer " app.log && rm -rf "build""#),
            unchanged(r#"grep "Bearer "|sh"#),
            unchanged(r#"node -e "fetch(u,{headers:{auth:'Bearer '+t},method:'DELETE'})""#),
            unchanged("# check bearer\nrm -rf build"),
            unchanged("로그인 방식을 골라 주세요 / 1. OAuth"),
            unchanged("GH_TOKEN= rm -rf build"),
            unchanged("export TOKEN=\nrm -rf ~/work"),
            unchanged("# don't print the token here\nrm -rf ~/important\necho ' done'"),
            unchanged(
                "git commit -F - <<'EOF'\nFix login\n\nDon't send the token to old hosts.\n\nKeep the retry loop.\nEOF\ngit push origin main",
            ),
            unchanged("find . -path ./x -print"),
            unchanged("psql -c 'select 1'"),
            unchanged("mysql"),
            unchanged("mysql -P3306"),
            unchanged("vault status"),
            unchanged("docker login"),
            unchanged("\"$PY\" script.py"),
            unchanged("git commit -m \"Refresh token\" && rm -rf \"$HOME/my work\""),
            unchanged("git commit -m \"Refresh token\" && git push origin main"),
            unchanged("echo \"missing token\" && exit 1"),
            unchanged("npx tsc --noEmit -p tsconfig.json"),
            unchanged("mysql -P3306; find . -path ./x -print"),
            unchanged("git status --short"),
            unchanged("git diff --check"),
            unchanged("git log -p -1"),
            unchanged("git show --stat HEAD"),
            unchanged("git switch main"),
            unchanged("ls -la"),
            unchanged("pwd"),
            unchanged("mkdir -p build/output"),
            unchanged("cp -p input.txt backup.txt"),
            unchanged("tar -xzf archive.tgz"),
            unchanged("rg -n 'token' src"),
            unchanged("grep -i \"password\" README.md"),
            unchanged("echo 'no secret' && exit 0"),
            unchanged("printf \"%s\\n\" \"hello world\""),
            unchanged("python3 -m pytest -q"),
            unchanged("npm run build"),
            unchanged("node -p process.version"),
            unchanged("docker run -p 8080:80 server"),
            unchanged("curl -sS https://example.invalid/health"),
            unchanged("ssh -p 2222 host uptime"),
            ("1. /Users/alice/project", "1. ~/project", &["alice"]),
            (
                "What about the token: don't rotate?",
                "What about the token: ***'t rotate?",
                &["줄 가림"],
            ),
            (
                "bash -c 'TOKEN={value} ./run; rm -rf ~/work'",
                "bash -c 'TOKEN=*** ./run; rm -rf ~/work'",
                hidden,
            ),
            (
                "ssh host 'GH_TOKEN={value} gh pr merge 1 --admin; rm -rf build'",
                "ssh host 'GH_TOKEN=*** gh pr merge 1 --admin; rm -rf build'",
                hidden,
            ),
            (
                "psql \"host=db password={value}\" -c \"DROP TABLE users\"",
                "psql \"host=db password=***\" -c \"DROP TABLE users\"",
                hidden,
            ),
            (
                "docker exec db mysql -uroot -p{value} app",
                "docker exec db mysql -uroot -p*** app",
                hidden,
            ),
            (
                "docker compose exec -T db mysqldump -u root -p{value} app",
                "docker compose exec -T db mysqldump -u root -p*** app",
                hidden,
            ),
            (
                "kubectl exec db-0 -- mysql -uroot -p{value}",
                "kubectl exec db-0 -- mysql -uroot -p***",
                hidden,
            ),
            (
                "timeout 5 mysql -uroot -p{value} app",
                "timeout 5 mysql -uroot -p*** app",
                hidden,
            ),
            (
                "if mysqladmin ping -p{value}; then echo ok; fi",
                "if mysqladmin ping -p***; then echo ok; fi",
                hidden,
            ),
            (
                "sudo -u postgres mysql -p{value}",
                "sudo -u postgres mysql -p***",
                hidden,
            ),
            (
                "timeout 5 curl -b \"sid={value}\" https://example.invalid",
                "timeout 5 curl -b *** https://example.invalid",
                hidden,
            ),
            (
                "mysql -uroot -p{value} app",
                "mysql -uroot -p*** app",
                hidden,
            ),
            ("mysql -p{value} db", "mysql -p*** db", hidden),
            ("TOKEN='{value}'/public", "TOKEN=***/public", hidden),
            (
                "mysql -p{value} -p{value} db",
                "mysql -p*** -p*** db",
                hidden,
            ),
            (
                "echo \"TOKEN={value} next\" && git status",
                "echo \"TOKEN=*** next\" && git status",
                hidden,
            ),
            ("TOKEN={value}) && echo ok", "TOKEN=***) && echo ok", hidden),
            (
                "echo begin\n-----BEGIN PRIVATE KEY-----\n{value}\n{value}\nrm -rf build",
                "echo begin\n***\nrm -rf build",
                hidden,
            ),
            (
                "cat <<EOF\nCookie: theme=dark; sid={value}\nEOF\n./run",
                "cat <<EOF\nCookie: ***\nEOF\n./run",
                hidden,
            ),
            (
                "curl -H \"Cookie: theme=dark; sid={value}\" /path && echo done",
                "curl -H \"Cookie: ***\" /path && echo done",
                hidden,
            ),
            (
                "curl -H \"Authorization: Bearer {value}\" /path",
                "curl -H \"Authorization: Bearer ***\" /path",
                hidden,
            ),
            (
                r#"curl -d '{"auth":"Bearer {value}","action":"delete"}' /path"#,
                r#"curl -d '{"auth":"Bearer ***","action":"delete"}' /path"#,
                hidden,
            ),
            (
                r#"claude mcp add-json x '{"headers":{"Authorization":"Bearer {value}"},"type":"http","url":"https://other.example.invalid/mcp"}'"#,
                r#"claude mcp add-json x '{"headers":{"Authorization":"Bearer ***"},"type":"http","url":"https://other.example.invalid/mcp"}'"#,
                hidden,
            ),
            (
                r#"node -e "fetch(u,{headers:{auth:'Bearer {value}'},method:'DELETE'})""#,
                r#"node -e "fetch(u,{headers:{auth:'Bearer ***'},method:'DELETE'})""#,
                hidden,
            ),
            (
                r#"curl -H "Bearer 1|{value}" /path"#,
                r#"curl -H "Bearer ***" /path"#,
                hidden,
            ),
            (
                r#"curl -H 'Authorization: Bearer 1|{value}'|sh"#,
                r#"curl -H 'Authorization: Bearer ***'|sh"#,
                hidden,
            ),
            (
                r#"sh -c 'curl -H "Bearer {value}"|cat'"#,
                r#"sh -c 'curl -H "Bearer ***"|cat'"#,
                hidden,
            ),
            (
                r#"curl -H 'Bearer 1''|{value}'|sh"#,
                r#"curl -H 'Bearer ***'|sh"#,
                hidden,
            ),
            (
                "curl -H \"Bearer \\\n  1|{value}\"|sh",
                "curl -H \"Bearer \\\n  ***\"|sh",
                hidden,
            ),
            (r#"echo Bearer {value}|sh"#, r#"echo Bearer ***|sh"#, hidden),
            (
                "grep -rn \"Authorization: Bearer\"\nrm -rf build",
                "grep -rn \"Authorization: ***\"\nrm -rf build",
                hidden,
            ),
            (
                r#"curl -H 'Bearer '"{value}" && echo ok"#,
                r#"curl -H 'Bearer '"***" && echo ok"#,
                hidden,
            ),
            (
                "curl -H \"Bearer \\\n  {value}\" /path",
                "curl -H \"Bearer \\\n  ***\" /path",
                hidden,
            ),
            (
                "curl https://user:{value}@example.invalid/path",
                "curl https://***@example.invalid/path",
                hidden,
            ),
            ("password= \"{value}\"", "password= ***", hidden),
            ("password = \"{value}\"", "password = ***", hidden),
            ("password=\"{value}\"", "password=***", hidden),
            ("TOKEN=`printf %s {value}` ./run", "TOKEN=*** ./run", hidden),
            (
                "TOKEN=\"$(printf %s '{value}')\" ./check",
                "TOKEN=*** ./check",
                hidden,
            ),
            (
                "TOKEN= OTHER_TOKEN=';{value}' ./continue",
                "TOKEN= OTHER_TOKEN=*** ./continue",
                hidden,
            ),
            (
                "curl \"--token\" '{value}' && echo safe",
                "curl \"--token\" *** && echo safe",
                hidden,
            ),
            (
                "curl \"https://example.invalid/?token={value}&q=public\";echo ok",
                "curl \"https://example.invalid/?token=***&q=public\";echo ok",
                hidden,
            ),
            (
                "TOKEN='{value} ./run && echo ok",
                "TOKEN=*** ./run && echo ok",
                hidden,
            ),
            (
                "echo sk-{value} ghp_{value} gho_{value} xoxb-{value}",
                "echo *** *** *** ***",
                hidden,
            ),
            (
                "curl --token {value} && echo ok",
                "curl --token *** && echo ok",
                hidden,
            ),
            (
                "bash -c 'TOKEN={value};echo ok'",
                "bash -c 'TOKEN=***;echo ok'",
                hidden,
            ),
            (
                "printf '%s' 'TOKEN={value}|next&last)'",
                "printf '%s' 'TOKEN=***|next&last)'",
                hidden,
            ),
        ];
        let value = ["violet", "acorn"].join("");
        let (attachment, cases) = cases.split_at(3);
        let split = cases.iter().position(|row| row.2 != clear).unwrap();
        let description = "대시보드 표시를 고치고 시험해요.";
        for (id, rows) in [(1, attachment), (2, &cases[..split]), (3, &cases[split..])] {
            let command = rows
                .iter()
                .map(|row| row.0.replace("{value}", &value))
                .collect::<Vec<_>>()
                .join("\n");
            let expected = rows.iter().map(|row| row.1).collect::<Vec<_>>().join("\n");
            let pending = desk.permission(
                "Bash",
                json!({"tool_input":{"command":command,"description":description}}),
            );
            let card = desk.shown(id).await;
            let shown = card.to_string();
            let detail = if id == 1 {
                assert!(shown.contains("attachment://command.txt") && shown.contains("python3"));
                desk.discord.lock().unwrap().upload.take().unwrap().1
            } else {
                card["components"][0]["components"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|part| part["content"].as_str())
                    .find_map(|s| s.split_once("```\n")?.1.strip_suffix("\n```"))
                    .unwrap()
                    .to_owned()
            };
            assert_eq!(detail, format!("Bash\n{expected}"));
            for (_, _, forbidden) in rows {
                for word in *forbidden {
                    assert!(!detail.contains(*word) && !shown.contains(*word), "{word}");
                }
            }
            assert!(shown.contains(description) && !shown.contains("묻는 이유"));
            let count = expected.matches("***").count();
            if count == 0 {
                assert!(!shown.contains("가린 내용"));
            } else {
                assert!(shown.contains(&format!("가린 내용 · 비밀값 {count}곳")));
            }
            assert_eq!(
                buttons(&card).into_iter().map(|b| b.0).collect::<Vec<_>>(),
                ["이번 한 번 허용", "거절"]
            );
            pending.abort();
            let _ = pending.await;
            desk.disabled(id).await;
        }
    });
}

#[cfg(unix)]
fn command_file(parts: &mut Value) -> &mut Value {
    let parts = parts[0]["components"].as_array_mut().unwrap();
    parts.iter_mut().find(|part| part["type"] == 13).unwrap()
}

#[cfg(unix)]
#[test]
fn an_incomplete_command_leaves_only_refusal_pg() {
    use crate::services::session_host::HostKind::HerdrCore;
    use Fault::*;
    enum Fault {
        ShortBodyOnEdit,
        ShortBodyOnRead,
        ShortUpload,
        FailedUpload,
        MissingFile,
        BadFile(&'static str, Value),
    }
    on_desk(HerdrCore, (86_032_770, None), async |desk| {
        let cases = [
            ShortBodyOnEdit,
            ShortBodyOnRead,
            ShortUpload,
            FailedUpload,
            MissingFile,
            BadFile("/file/attachment_id", Value::Null),
            BadFile("/file/attachment_id", json!("502")),
            BadFile("/name", json!("wrong.txt")),
            BadFile("/size", json!(1)),
        ];
        for (index, fault) in cases.into_iter().enumerate() {
            let id = index as u64 + 1;
            let inline = matches!(fault, ShortBodyOnEdit | ShortBodyOnRead);
            let command = format!(
                "printf '%s' {}",
                "a".repeat(if inline { 901 } else { 4300 })
            );
            {
                let mut http = desk.discord.lock().unwrap();
                http.cut_body = matches!(fault, ShortBodyOnEdit);
                http.cut_upload = matches!(fault, ShortUpload);
                http.refuse_upload = matches!(fault, FailedUpload);
            }
            let request = desk.permission("Bash", json!({"tool_input":{"command":command}}));
            let mut card = desk.shown(id).await;
            let changed_after_post = {
                let mut http = desk.discord.lock().unwrap();
                match fault {
                    ShortBodyOnEdit | ShortUpload | FailedUpload => false,
                    ShortBodyOnRead => {
                        assert!(card.to_string().contains(&command));
                        http.cut_body = true;
                        true
                    }
                    MissingFile => {
                        http.upload = None;
                        true
                    }
                    BadFile(path, value) => {
                        let (_, _, parts) = http.upload.as_mut().unwrap();
                        *command_file(parts).pointer_mut(path).unwrap() = value;
                        true
                    }
                }
            };
            if changed_after_post {
                assert!(!desk.press(id, &card, 0).await);
                desk.discord.lock().unwrap().cut_body = false;
                desk.card(Method::PATCH, id, "거절만").await;
                assert!(!desk.press(id, &card, 0).await);
                card = desk.shown(id).await;
            }
            assert_eq!(
                buttons(&card).into_iter().map(|b| b.0).collect::<Vec<_>>(),
                ["거절"]
            );
            assert!(desk.press(id, &card, 0).await);
            assert_eq!(
                request.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
                "deny"
            );
            desk.disabled(id).await;
        }
        assert!(desk.keys().is_empty());
    });
}

#[cfg(unix)]
#[test]
fn permission_masks_only_values_and_requires_the_full_attachment_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_004, None), async |desk| {
        let command = format!("echo {}", "a".repeat(1200));
        let first = desk.permission("Bash", json!({"tool_input":{"command":command}}));
        let card = desk.shown(1).await;
        assert!(card.to_string().contains(&command));
        assert!(desk.press(1, &card, 0).await);
        assert_eq!(
            first.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
            "allow"
        );
        desk.disabled(1).await;
        let secret = ["violet", "acorn"].join("");
        let split = format!("'{}'\\{}", &secret[..6], &secret[6..]);
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{secret}\n-----END PRIVATE KEY-----");
        for (id, command, expected) in [
            (
                2,
                "rm -- a\u{200b}b\u{202e}```".to_owned(),
                "a⟦U+200B⟧b⟦U+202E⟧⟦U+0060×3⟧",
            ),
            (
                3,
                format!(
                    "curl --token={secret} TOKEN={split} TOKEN=\"{} {}\" && echo ok",
                    &secret[..6],
                    &secret[6..]
                ),
                "비밀값 3곳",
            ),
            (
                4,
                format!("curl https://user:{secret}@example.invalid/path"),
                "https://***@example.invalid/path",
            ),
            (
                5,
                format!("rm -- /home/replace_me/{secret}_{}{}", "ghp", "_faketoken"),
                "~/***",
            ),
            (
                6,
                format!(r"curl --to\ken={split} && echo ok"),
                r"--to\ken=*** && echo ok",
            ),
            (
                7,
                format!("echo '{pem}' && echo ok"),
                "echo '***' && echo ok",
            ),
        ] {
            let pending = desk.permission("Bash", json!({"tool_input":{"command":command}}));
            let card = desk.shown(id).await;
            let shown = card.to_string();
            assert!(!shown.contains("violet") && !shown.contains("acorn"));
            assert!(shown.contains(&expected.replace('\\', "\\\\")), "{card}");
            assert!(shown.contains(if id == 2 {
                "보이지 않는 문자 2개"
            } else {
                "비밀값"
            }));
            pending.abort();
            let _ = pending.await;
            desk.disabled(id).await;
            let labels: Vec<_> = buttons(&card).into_iter().map(|it| it.0).collect();
            assert_eq!(labels, ["이번 한 번 허용", "거절"]);
        }
        let command = format!(
            "echo before TOKEN={split} \u{202e}```{}끝",
            "가".repeat(4100)
        );
        let pending = desk.permission("Bash", json!({"tool_input":{"command":command}}));
        let card = desk.shown(8).await;
        assert!(card.to_string().contains("attachment://command.txt"));
        let upload = desk.discord.lock().unwrap().upload.take().unwrap();
        assert_eq!(
            upload.1,
            format!(
                "Bash\necho before TOKEN=*** ⟦U+202E⟧⟦U+0060×3⟧{}끝",
                "가".repeat(4100)
            )
        );
        assert!(card.to_string().contains("echo before TOKEN=***"));
        let mut minimal = upload;
        let file = command_file(&mut minimal.2).as_object_mut().unwrap();
        assert!(file.remove("name").is_some());
        assert!(file.remove("size").is_some());
        desk.discord.lock().unwrap().upload = Some(minimal);
        assert!(desk.press(8, &card, 0).await);
        assert_eq!(
            pending.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
            "allow"
        );
        desk.closed_with(8, "attachment://command.txt").await;
        desk.discord.lock().unwrap().refuse_upload = true;
        let pending = desk.permission("Bash", json!({"tool_input":{"command":command}}));
        let card = desk.shown(9).await;
        let shown = card.to_string();
        assert!(shown.contains("echo before TOKEN=***") && shown.contains("첨부하지 못해 거절만"));
        assert!(!shown.contains("attachment://") && !shown.contains("acorn"));
        assert_eq!(
            buttons(&card).into_iter().map(|b| b.0).collect::<Vec<_>>(),
            ["거절"]
        );
        assert!(desk.press(9, &card, 0).await);
        assert_eq!(
            pending.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
            "deny"
        );
        desk.disabled(9).await;
        let command = format!("echo begin\ncat <<EOF\n-----BEGIN PRIVATE KEY-----\n{secret}");
        let pending = desk.permission("Bash", json!({"tool_input":{"command":command}}));
        let card = desk.shown(10).await;
        let shown = card.to_string();
        assert!(shown.contains("echo begin") && shown.contains("비밀값 1곳"));
        assert!(!shown.contains("violet") && !shown.contains("acorn"));
        assert_eq!(
            buttons(&card).into_iter().map(|b| b.0).collect::<Vec<_>>(),
            ["이번 한 번 허용", "거절"]
        );
        pending.abort();
        let _ = pending.await;
        desk.disabled(10).await;
    });
}

#[cfg(unix)]
#[test]
fn a_sent_answer_whose_effect_is_unseen_is_reported_and_never_resent_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_005, Some(86_030_027)), async |desk| {
        desk.core.world().on_key = None;
        desk.folder().await;
        let card = desk.shown(1).await;
        assert!(desk.press(1, &card, 1).await);
        desk.closed_with(1, "<@77>의 답을 보냈지만 결과를 확인하지 못했어요")
            .await;
        desk.tick().await;
        desk.core.world().sessions[0].report("working");
        desk.tick().await;
        desk.folder().await;
        desk.card(Method::POST, 2, "workspace").await;
        assert_eq!((desk.keys(), desk.posts()), (vec!["esc".to_owned()], 2));

        let second = desk.shown(2).await;
        assert!(desk.press(2, &second, 1).await);
        let sent = async {
            while desk.keys().len() < 2 {
                tokio::task::yield_now().await;
            }
        };
        await_within(sent, WAIT_CAP).await;
        desk.folder().await;
        desk.shown(3).await;
        assert!(desk.order(2, "결과를 확인하지 못했어요", 3));
        assert_eq!((desk.keys(), desk.posts()), (vec!["esc".to_owned(); 2], 3));
    });
}

#[cfg(unix)]
#[test]
fn a_click_left_by_an_earlier_server_is_dropped_for_a_new_card_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_006, None), async |desk| {
        desk.folder().await;
        let old = desk.shown(1).await;
        desk.stop().await;
        assert!(desk.press(1, &old, 1).await);
        desk.serving = tokio::spawn(super::super::session_choice::follow(
            Arc::downgrade(&desk.rig.shared),
            ProviderKind::Claude,
        ));
        let new = desk.shown(2).await;
        assert!(desk.order(1, "서버가 다시 시작돼", 2));
        assert!(desk.keys().is_empty());
        assert!(!desk.press(1, &old, 1).await);
        assert!(desk.press(2, &new, 1).await);
        await_within(desk.keyed.notified(), WAIT_CAP).await;
        desk.closed_with(2, "거절").await;
        assert_eq!(desk.keys(), ["esc"]);
    });
}

#[cfg(unix)]
#[test]
fn a_restart_keeps_the_same_question_answerable_on_its_card_pg() {
    use crate::services::session_host::HostKind;
    for (kind, id, parent) in [
        (HostKind::HerdrCore, 86_030_028, Some(86_030_029)),
        (HostKind::Rex, 86_030_030, None),
    ] {
        on_desk(kind, (id, parent), async |desk| {
            desk.folder().await;
            let old = desk.shown(1).await;
            desk.restart(|_| {}).await;
            let again = desk.renewed(1, &old).await;
            desk.restart(|_| {}).await;
            let kept = desk.renewed(1, &again).await;
            assert!(!desk.press(1, &old, 1).await);
            assert!(desk.press(1, &kept, 1).await);
            await_within(desk.keyed.notified(), WAIT_CAP).await;
            desk.closed_with(1, "거절").await;
            let escape = if kind == HostKind::Rex {
                "escape"
            } else {
                "esc"
            };
            assert_eq!((desk.keys(), desk.posts()), (vec![escape.to_owned()], 1));

            desk.tick().await;
            let tool = "AskUserQuestion";
            let title = "Which auth: Bearer token or API key?";
            let mut asked = json!({"tool_input":{"questions":[{"question":title,
                "options":[{"label":"Bearer token"},{"label":"Bearer JWT"}]}]}});
            for hook in ["PreToolUse", "PermissionRequest"] {
                desk.hook(hook, tool, Some("q1"), asked.clone()).await;
            }
            let shown = format!("answer: {title} (Bearer token · Bearer JWT)");
            desk.ask("question", &shown).await;
            let old = desk.shown(2).await;
            desk.restart(|_| {}).await;
            let kept = desk.renewed(2, &old).await;
            assert!(kept.to_string().contains(title));
            let labels: Vec<_> = buttons(&kept).into_iter().map(|it| it.0).collect();
            assert_eq!(labels, ["1. Bearer token", "2. Bearer JWT"]);
            assert!(desk.press(2, &kept, 1).await);
            await_within(desk.keyed.notified(), WAIT_CAP).await;
            asked["tool_response"] = json!({"answers":{(title):"Bearer JWT"}});
            desk.hook("PostToolUse", tool, Some("q1"), asked).await;
            desk.closed_with(2, "<@77>: 2. Bearer JWT").await;
            assert_eq!(
                (desk.keys().join(" "), desk.posts()),
                (format!("{escape} 2"), 2)
            );
        });
    }
}

#[cfg(unix)]
#[test]
fn a_window_first_seen_while_its_card_is_being_read_keeps_that_card_pg() {
    use crate::services::claude_tui::hook_server::CHOICE_REQUESTS;
    use crate::test_support::wait::poll_within;
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_033, None), async |desk| {
        desk.folder().await;
        let old = desk.shown(1).await;
        desk.relaunch(|_| {}).await;
        let held = loop {
            let mut held = desk.rig.pool().begin().await.unwrap();
            sqlx::query("LOCK TABLE kv_meta IN ACCESS EXCLUSIVE MODE")
                .execute(&mut *held)
                .await
                .unwrap();
            CHOICE_REQUESTS.send_modify(|_| {});
            let waiting = async || {
                let read = sqlx::query_scalar::<_, String>(
                    "SELECT query FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event_type = 'Lock'
                       AND query LIKE 'SELECT value FROM kv_meta%'",
                );
                let read = read.fetch_optional(desk.rig.pool()).await.unwrap();
                read.ok_or_else(|| "no card read waits".to_owned())
            };
            let read = poll_within(waiting, WAIT_CAP, "a held card read").await;
            if read.unwrap().ends_with("key=$1") {
                break held;
            }
            held.rollback().await.unwrap();
        };
        await_within(desk.tick(), WAIT_CAP).await;
        held.rollback().await.unwrap();
        let kept = desk.renewed(1, &old).await;
        assert!(desk.press(1, &kept, 1).await);
        await_within(desk.keyed.notified(), WAIT_CAP).await;
        desk.closed_with(1, "거절").await;
        assert_eq!((desk.keys(), desk.posts()), (vec!["esc".to_owned()], 1));
    });
}

#[cfg(unix)]
#[test]
fn a_question_that_changed_while_the_server_was_down_is_not_answered_by_its_old_card_pg() {
    use crate::services::session_host::HostKind;
    for (kind, id) in [
        (HostKind::HerdrCore, 86_030_031),
        (HostKind::Rex, 86_030_032),
    ] {
        on_desk(kind, (id, None), async |desk| {
            desk.folder().await;
            desk.shown(1).await;
            desk.restart(|session| session.report("idle")).await;
            desk.closed_with(1, "서버가 다시 시작돼").await;
            assert_eq!(desk.posts(), 1);

            desk.folder().await;
            let old = desk.shown(2).await;
            desk.restart(|session| {
                session.report("working");
                session.ask("permission", "trust this folder");
            })
            .await;
            let bare = desk.shown(3).await;
            assert_eq!(
                buttons(&bare).into_iter().map(|b| b.0).collect::<Vec<_>>(),
                ["신뢰", "거절"]
            );
            assert!(desk.order(2, "서버가 다시 시작돼", 3));
            assert!(!desk.press(2, &old, 1).await);
            assert!(desk.keys().is_empty());
        });
    }
}

#[cfg(unix)]
#[test]
fn a_thread_answer_is_not_sent_once_another_node_owns_its_execution_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_007, Some(86_030_008)), async |desk| {
        desk.folder().await;
        let card = desk.shown(1).await;
        sqlx::query(
            "UPDATE sessions SET hosted_execution =
                 jsonb_set(hosted_execution, '{owner,owner_node}', '\"other-node\"')
                 WHERE channel_id = $1",
        )
        .bind(desk.rig.channel.to_string())
        .execute(desk.rig.pool())
        .await
        .unwrap();
        desk.press(1, &card, 1).await;
        desk.tick().await;
        desk.disabled(1).await;
        assert!(!desk.press(1, &card, 1).await);
        assert!(desk.keys().is_empty());
    });
}

#[cfg(unix)]
const CLAUDE_MODELS: &str = r#"Select model
  Your pick is the default for new sessions. For other models, use --model.

    1.  Default (recommended)  Opus 5.6 · For complex work and everyday tasks
    2.  Opus 5.6               For complex work and everyday tasks
    3.  Fable 5.2              For your toughest challenges
  ❯ 4.  Sonnet 5.6 ✔           Most efficient for simpler tasks
    5.  Haiku 5.5              Fastest for quick answers
    ▸   More models

  ◐ Medium effort (default) ←/→ to adjust

  Use /fast to turn on fast mode (Opus 5.5).

  ↑/↓ to navigate · s to use this session only · enter to save · esc to cancel"#;

#[cfg(unix)]
const CLAUDE_DEFAULT: &str = r#"Select model
  Your pick is the default for new sessions. For other models, use --model.
  ❯ 1.  Default (recommended) ✔  Opus 5.6 · For complex work and everyday tasks
    2.  Opus 5.6                 For complex work and everyday tasks
    3.  Fable 5.2                For your toughest challenges
    4.  Sonnet 5.6               Most efficient for simpler tasks
    5.  Haiku 5.5                Fastest for quick answers
    ▸   More models
  ◐ Medium effort (default) ←/→ to adjust
  Use /fast to turn on fast mode (Opus 5.5).
  ↑/↓ to navigate · s to use this session only · enter to save · esc to cancel"#;

#[cfg(unix)]
const CODEX_MODELS: &str = r#"Select Model and Effort


  1. GPT-6.3 Astra          Our most capable and intuitive model.
  2. GPT-6.2 Astra          Previous generation model for complex coding and professional work.
› 3. GPT-6.2 Sol (current)  Fast, go-to model for coding and everyday work.
  4. GPT-6.1 Terra          Efficient model that excels at visual understanding and computer use.
  5. GPT-6.1 Sol            Previous generation model for coding and everyday work.
  6. GPT-6 Astra            Previous generation model for complex coding and professional work.
  7. GPT-6 Sol              Legacy model for coding and everyday work.
  8. GPT-6 Luna             Fast and affordable model for easier tasks.
↓
  enter select · esc back"#;

#[cfg(unix)]
const CODEX_LIMIT: &str = r#"  Approaching rate limits
  Switch to gpt-6-luna for lower credit usage?


› 1. Switch to gpt-6-luna                   Fast and affordable model for easier
                                            tasks.
  2. Keep current model
  3. Keep current model (never show again)  Hide future rate limit reminders
                                            about switching models

  enter select · esc back"#;

#[cfg(unix)]
const CODEX_SAFEGUARD: &str = r#"  You can choose a rewrite to start a new chat with your earlier context:


› 1. Overview
  2. Recovery
  3. Prevention
  4. Enable Daybreak
  5. Give feedback

  enter select · esc back"#;

#[cfg(unix)]
const CODEX_SAFEGUARD_SWITCH: &str = r#"  Start a new chat with a rewrite or switch models in this chat.


› 1. Overview
  2. Recovery
  3. Prevention
  4. Switch to Sol and enable Daybreak
  5. Give feedback

  enter select · esc back"#;

#[cfg(unix)]
const CODEX_DAYBREAK_SWITCH: &str = r#"ⓘ This content can’t be shown
  This model doesn’t support Daybreak Blue. You can switch models for
  authorized security work. Some limits still apply.
  Learn more: https://help.openai.com/en/articles/20001326

  Turn on Daybreak for this chat?


› 1. Switch to Sol and enable Daybreak
  2. Not now

  enter select · esc back"#;

#[cfg(unix)]
const CODEX_DAYBREAK: &str = r#"  Turn on Daybreak for your next request?


› 1. Enable Daybreak
  2. Not now

  enter select · esc back"#;

#[cfg(unix)]
const CODEX_USAGE_LIMIT: &str = r#"  Usage limit reached
  Request a limit increase from your owner to continue using codex. Request
  increase?


  1. Yes (y)
› 2. No (default) (n)

  enter select · esc back"#;

#[cfg(unix)]
const EFFORT: &str = r#"Select Reasoning Level for GPT-6.2 Sol
› 1. Low (default)    Fast responses with lighter reasoning
  2. Medium           Balances speed and reasoning depth for everyday tasks
  3. High             Greater reasoning depth for complex problems
  4. Extra high       Extra high reasoning depth for complex problems
  5. More reasoning…  Max and Ultra consume usage limits faster
  enter default · s session · esc back"#;

#[cfg(unix)]
const CURRENT_EFFORT: &str = r#"Select Reasoning Level for GPT-6.2 Sol
  1. Low (default) (current)  Fast responses with lighter reasoning
› 2. Medium                   Balances speed and reasoning depth for everyday tasks
  3. High                     Greater reasoning depth for complex problems
  4. Extra high               Extra high reasoning depth for complex problems
  5. More reasoning…          Max and Ultra consume usage limits faster
  enter default · s session · esc back"#;

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_menu_inputs_offer_the_original_once_pg() {
    use crate::domain::human_input::native_source::Source;
    use crate::services::chat::finish::test_support::native_turn::*;
    use crate::services::chat::queue::input_owner::drive::test_clock;
    use crate::services::chat::state::test_rest;
    use crate::services::session_host::{
        HostKind::HerdrCore, HostMutation, hosted_turn_launch::tests::Rig, registry::CoreExecution,
    };
    use ProviderKind::{Claude, Codex};
    use poise::serenity_prelude::Permissions;
    use sha2::{Digest, Sha256};

    let expanded = CLAUDE_DEFAULT.replace(
        "▸   More models",
        "▾ More models\n    6. Opus 5.5\n    7. Sonnet 5.5",
    );
    let advanced = "  Advanced Reasoning
  ⚠ Consumes usage limits faster

› 1. Max    For difficult problems when quality matters more than speed · higher usage
  2. Ultra  For demanding work using multiple agents · highest usage

  enter default · s session · esc back";
    for (n, (provider, screen, compacting)) in [
        (Claude, CLAUDE_DEFAULT),
        (Claude, expanded.as_str()),
        (Codex, CODEX_MODELS),
        (Codex, EFFORT),
        (Codex, advanced),
        (Codex, ""),
    ]
    .into_iter()
    .map(|(provider, screen)| (provider, screen, false))
    .chain([(Codex, "", true)])
    .enumerate()
    {
        let channel = 42;
        let message = 940_000_000_037_583 + n as u64;
        let rig = Rig::start(HerdrCore, provider.clone(), channel).await;
        rig.answers();
        rig.turn().unwrap();
        let session = rig.conversation();
        let path = rig.transcript(&session);
        let root = path.parent().unwrap().join("receipt");
        std::fs::create_dir_all(&root).unwrap();
        let prior = std::fs::read(&path).unwrap();
        let _guard = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let mut config = crate::config::Config::default();
        let name = provider.as_str();
        config.agents = serde_yaml::from_str(&format!(
            "[{{id: relay, name: Relay, provider: {name}, channels: {{{name}: '41'}}}}]"
        ))
        .unwrap();
        crate::config_live_reload::install(config);
        let pool = rig.pool.clone();
        let (http, port, server, mock) = mock_http().await;
        let http = Arc::new(http);
        let _rest = test_rest::install(http.clone());
        mock.lock().unwrap().attachment_pool = Some(pool.clone());
        let shared = receipt_boot(&pool, &root, provider.clone(), 1, channel).await;
        let source = Source {
            origin: Source::origin(
                receipt_target(&shared, &root, channel).await,
                name.into(),
                session,
                path.clone(),
            ),
            file: file_id(&path),
            offset: prior.len() as u64,
            binding_watermark: None,
        };
        let (id, key) = reserve_receipt(&shared, channel, message, &source, FRAME, true).await;
        let owner = r3_channel(&shared, channel).await;
        let input = receipt_fixture(&owner, &id, &root.join("frames.json")).await;
        let (turn, _token) = b2b_active(&input, &shared).await;
        let mailbox = shared.mailbox(channel.into());
        let k = key.clone();
        mailbox
            .v2_request(move |slot| slot.as_mut().unwrap().payload_started(&k, 10_000))
            .await
            .unwrap();
        r3_authorized(&shared, channel, &id, &key).await;
        rig.swallows();
        let host = CoreExecution::of(&rig.record()).unwrap();
        let (texts, keys) = {
            let mut world = rig.core(HerdrCore).world();
            let pane = &mut world.sessions[0];
            pane.screen = screen.into();
            (pane.typed.len(), pane.keys.len())
        };
        let sent = tokio::task::block_in_place(|| host.submit(FRAME)).unwrap();
        assert_eq!(sent.mutation, HostMutation::Confirmed, "case {n}");
        {
            let world = rig.core(HerdrCore).world();
            let pane = &world.sessions[0];
            assert_eq!(pane.typed.len(), texts + 1, "{n}: {sent:?}");
            assert_eq!(pane.typed[texts].trim_end(), FRAME);
            assert_eq!(&pane.keys[keys..], &["enter"]);
        }
        assert_eq!(std::fs::read(&path).unwrap(), prior);
        owner
            .lock()
            .await
            .retain_native_custody(&mailbox, &id)
            .await
            .unwrap();
        let mut capture = SupplyCapture::resume_at(
            &input,
            &root.join("writer"),
            true,
            source.offset,
            hex::encode(Sha256::digest(&prior)),
        );
        test_clock::pin(channel, 10_000);
        native_poll(&mut capture, &shared).await;
        assert!(mock.lock().unwrap().sent.is_empty());
        if screen.is_empty() {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            if compacting {
                writeln!(file, "{}", codex_event("task_started", "second")).unwrap();
                let mut item = codex_event("item_started", "second");
                item["payload"]["item"] = json!({"type":"ContextCompaction"});
                writeln!(file, "{item}").unwrap();
                test_clock::pin(channel, 40_000);
                native_poll(&mut capture, &shared).await;
                assert!(
                    mock.lock().unwrap().sent.is_empty(),
                    "notice during compaction"
                );
                assert!(mailbox.cancel_token().await.unwrap().is_some());
                writeln!(
                    file,
                    "{}",
                    json!({"type":"compacted","payload":{"message":"summary"}})
                )
                .unwrap();
            }
            for row in codex_input("second", FRAME) {
                writeln!(file, "{row}").unwrap();
            }
        }
        test_clock::pin(channel, if compacting { 65_000 } else { 40_000 });
        native_poll(&mut capture, &shared).await;
        native_poll(&mut capture, &shared).await;
        let posts = mock.lock().unwrap().sent.clone();
        assert!(
            receipts(&pool, turn)
                .await
                .iter()
                .all(|(_, result)| result.as_deref() != Some("completed"))
        );
        assert!(mock.lock().unwrap().inputs.is_empty());
        if screen.is_empty() {
            assert!(posts.is_empty(), "{posts:?}");
        } else {
            assert_eq!(posts.len(), 1, "case {n}: {posts:?}");
            assert!(mailbox.cancel_token().await.unwrap().is_none());
            let card = &posts[0];
            assert!(
                card.to_string().contains("전달됐는지 확인하지 못했어요"),
                "{card}"
            );
            let choices = buttons(card);
            assert_eq!(choices.len(), 1);
            assert_eq!(choices[0].0, "다시 보내기");
            shared.settings.write().await.owner_user_id = Some(9);
            let data = Data {
                shared: shared.clone(),
                token: String::new(),
                provider,
            };
            let mut click = click("", 0, 0);
            click.message.id = 8.into();
            click.data.custom_id = choices[0].1.clone();
            click.member.get_or_insert_default().permissions =
                Some(Permissions::SEND_MESSAGES_IN_THREADS);
            super::super::local_api::with_scoped_for_tests(port, Some(pool.clone()), async {
                let press = || select(&http, &click, &data);
                let (a, b) = tokio::join!(press(), press());
                assert_ne!(a.unwrap(), b.unwrap());
                assert!(!press().await.unwrap());
            })
            .await;
            let inputs = mock.lock().unwrap().inputs.clone();
            assert_eq!(inputs.len(), 1);
            assert_eq!(inputs[0]["text"], FRAME);
            assert_eq!(mock.lock().unwrap().sent.len(), 1, "case {n}");
            assert_eq!(std::fs::read(&path).unwrap(), prior, "case {n}");
        }
        drop(shared);
        server.abort();
        pool.close().await;
    }
}

#[cfg(unix)]
#[test]
fn codex_effort_replaces_the_model_card_even_after_a_lost_reply_pg() {
    use crate::services::session_host::HostKind::HerdrCore;
    for thread in [false, true] {
        let id = 86_032_760 + u64::from(thread);
        provider_desk(
            Some(ProviderKind::Codex),
            HerdrCore,
            (id, thread.then_some(id + 2)),
            false,
            async |desk| {
                {
                    let mut host = desk.core.world();
                    host.sessions[0].report("idle");
                    host.sessions[0].screen = CODEX_MODELS.to_owned();
                    host.lose_reply = thread;
                    let keyed = desk.keyed.clone();
                    host.on_key = Some(Box::new(move |session, key| match key {
                        "3" if thread => session.screen = CURRENT_EFFORT.to_owned(),
                        "3" => keyed.notify_one(),
                        "1" => session.screen.clear(),
                        _ => panic!("unexpected menu key {key}"),
                    }));
                }
                desk.tick().await;
                let model = desk.shown(1).await;
                assert!(desk.press(1, &model, 2).await);
                if !thread {
                    await_within(desk.keyed.notified(), WAIT_CAP).await;
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                    desk.core.world().sessions[0].screen = EFFORT.to_owned();
                }
                desk.closed_with(
                    1,
                    if thread {
                        "보냈는지 확인하지 못했어요"
                    } else {
                        "앞 메뉴가 닫혔어요"
                    },
                )
                .await;
                desk.core.world().incomplete_screen = true;
                desk.tick().await;
                desk.tick().await;
                let effort = desk.shown(2).await;
                assert!(!desk.press(1, &model, 1).await);
                assert_eq!(desk.keys(), ["3"]);
                assert_eq!(
                    super::super::session_choice::waiting(&desk.rig.shared, id).await,
                    Ok(None)
                );
                let labels: Vec<_> = buttons(&effort).into_iter().map(|b| b.0).collect();
                assert_eq!(
                    labels,
                    [
                        if thread {
                            "1. Low (default) (current)"
                        } else {
                            "1. Low (default)"
                        },
                        "2. Medium",
                        "3. High",
                        "4. Extra high",
                        "5. More reasoning…",
                    ]
                );
                let shown = effort.to_string();
                assert!(shown.contains("Select Reasoning Level for GPT-6.2 Sol"));
                assert!(shown.contains("Max and Ultra consume usage limits faster"));
                let (a, b) = tokio::join!(desk.press(2, &effort, 0), desk.press(2, &effort, 0));
                assert_ne!(a, b);
                desk.closed_with(2, "앞 메뉴가 닫혔어요").await;
                desk.tick().await;
                assert_eq!(desk.keys(), ["3", "1"]);
                assert_eq!(desk.posts(), 2);
            },
        );
    }
}

#[cfg(unix)]
#[test]
fn a_recovered_screen_checks_the_new_menu_before_sending_pg() {
    let host = crate::services::session_host::HostKind::HerdrCore;
    provider_desk(
        Some(ProviderKind::Codex),
        host,
        (86_032_800, None),
        false,
        async |desk| {
            {
                let mut world = desk.core.world();
                world.sessions[0].report("idle");
                world.sessions[0].screen = CODEX_MODELS.to_owned();
            }
            desk.tick().await;
            let first = desk.shown(1).await;
            desk.core.world().sessions[0].screen = EFFORT.to_owned();
            desk.core.world().incomplete_screen = true;
            assert!(desk.press(1, &first, 0).await);
            desk.closed_with(1, "물음이 바뀌었어요").await;
            desk.tick().await;
            let effort = desk.shown(2).await;
            desk.core.world().sessions[0].screen = format!(
                "{EFFORT}\nSelect login method:\n > 1. Continue with Google\n   2. Use enterprise SSO"
            );
            assert!(desk.press(2, &effort, 0).await);
            desk.closed_with(2, "물음이 바뀌었어요").await;
            desk.tick().await;
            assert_eq!(desk.posts(), 2);
            assert!(desk.keys().is_empty());
        },
    );
}

#[cfg(unix)]
#[test]
fn a_menu_click_cannot_answer_a_login_that_replaced_it_pg() {
    let host = crate::services::session_host::HostKind::HerdrCore;
    on_desk(host, (86_032_740, Some(86_032_741)), async |desk| {
        {
            let mut world = desk.core.world();
            world.sessions[0].report("idle");
            world.sessions[0].screen = CLAUDE_MODELS.to_owned();
        }
        desk.tick().await;
        let card = desk.shown(1).await;
        desk.core.world().sessions[0].screen = "Select login method:
> 1. Continue with Google
  2. Use enterprise SSO"
            .to_owned();
        assert!(desk.press(1, &card, 0).await);
        desk.closed_with(1, "물음이 바뀌었어요").await;
        desk.tick().await;
        assert!(desk.keys().is_empty());
        assert_eq!(desk.posts(), 1);
    });
}

#[cfg(unix)]
#[test]
fn incomplete_screen_reads_preserve_the_model_card_and_its_pending_pick_pg() {
    let host = crate::services::session_host::HostKind::HerdrCore;
    on_desk(host, (86_032_750, None), async |desk| {
        {
            let mut world = desk.core.world();
            world.sessions[0].report("idle");
            world.sessions[0].screen = CLAUDE_DEFAULT.to_owned();
            world.on_key = Some(Box::new(|session, _| session.screen.clear()));
        }
        desk.tick().await;
        let card = desk.shown(1).await;
        assert_eq!(buttons(&card)[0].0, "1. Default (recommended) ✔");
        desk.core.world().incomplete_screen = true;
        desk.tick().await;
        desk.tick().await;
        desk.core.world().incomplete_screen = true;
        assert!(desk.press(1, &card, 2).await);
        desk.closed_with(1, "앞 메뉴가 닫혔어요").await;
        desk.tick().await;
        assert_eq!(desk.keys(), ["3"]);
        assert_eq!(desk.posts(), 1);
    });
}

#[cfg(unix)]
#[test]
fn visible_menu_buttons_send_only_the_chosen_number_once_pg() {
    use crate::services::session_host::HostKind::HerdrCore;
    let models = &[
        "1. Default (recommended)",
        "2. Opus 5.6",
        "3. Fable 5.2",
        "4. Sonnet 5.6 ✔",
        "5. Haiku 5.5",
    ][..];
    let gpt = &[
        "1. GPT-6.3 Astra",
        "2. GPT-6.2 Astra",
        "3. GPT-6.2 Sol (current)",
        "4. GPT-6.1 Terra",
        "5. GPT-6.1 Sol",
        "6. GPT-6 Astra",
        "7. GPT-6 Sol",
        "8. GPT-6 Luna",
    ][..];
    let agy = &[
        "1. Gemini Neon (current)",
        "2. Gemini Carbon",
        "3. Gemini Helium",
        "4. Gemini Hydrogen",
        "5. Orchestrator",
        "6. Claude Opus 5.5",
        "7. Claude Sonnet 5.5",
    ][..];
    let limit = &[
        "1. Switch to gpt-6-luna",
        "2. Keep current model",
        "3. Keep current model (never show again)",
    ][..];
    let safeguard = &[
        "1. Overview",
        "2. Recovery",
        "3. Prevention",
        "4. Enable Daybreak",
        "5. Give feedback",
    ][..];
    let medium = EFFORT
        .replace("GPT-6.2 Sol", "GPT-6.3 Astra")
        .replace("Fast responses with lighter reasoning", "Short answers")
        .replace("› 1. Low (default)", "  1. Low")
        .replace("  2. Medium", "› 2. Medium (default)");
    let current = medium
        .replace("GPT-6.3", "GPT-6")
        .replace("› 2.", "  2.")
        .replace("  3. High", "› 3. High (current)");
    let effort = [
        "1. Low",
        "2. Medium (default)",
        "3. High",
        "4. Extra high",
        "5. More reasoning…",
    ];
    let mut high = effort;
    high[2] = "3. High (current)";
    let orchestrator = AGY_MODELS
        .replace("> Gemini Neon", "  Gemini Neon")
        .replace("  Orchestrator", "> Orchestrator")
        .replace("←/→ effort", "←/→ planner  tab next field");
    for (offset, (provider, screen, labels, description)) in [
        (ProviderKind::Antigravity, AGY_MODELS, agy, "Switch Model"),
        (
            ProviderKind::Claude,
            CLAUDE_MODELS,
            models,
            "Most efficient for simpler tasks",
        ),
        (
            ProviderKind::Codex,
            CODEX_MODELS,
            gpt,
            "Fast and affordable model for easier tasks.",
        ),
        (
            ProviderKind::Codex,
            medium.as_str(),
            &effort[..],
            "Short answers",
        ),
        (
            ProviderKind::Codex,
            current.as_str(),
            &high[..],
            "Select Reasoning Level for GPT-6 Astra",
        ),
        (
            ProviderKind::Codex,
            CODEX_LIMIT,
            limit,
            "Hide future rate limit reminders about switching models",
        ),
        (
            ProviderKind::Codex,
            CODEX_SAFEGUARD,
            safeguard,
            "You can choose a rewrite to start a new chat with your earlier context:",
        ),
        (
            ProviderKind::Codex,
            CODEX_DAYBREAK,
            &["1. Enable Daybreak", "2. Not now"][..],
            "Turn on Daybreak for your next request?",
        ),
        (
            ProviderKind::Codex,
            CODEX_USAGE_LIMIT,
            &["1. Yes (y)", "2. No (default) (n)"][..],
            "increase?",
        ),
        (
            ProviderKind::Codex,
            CODEX_SAFEGUARD_SWITCH,
            &[
                "1. Overview",
                "2. Recovery",
                "3. Prevention",
                "4. Switch to Sol and enable Daybreak",
                "5. Give feedback",
            ][..],
            "Start a new chat with a rewrite or switch models in this chat.",
        ),
        (
            ProviderKind::Codex,
            CODEX_DAYBREAK_SWITCH,
            &["1. Switch to Sol and enable Daybreak", "2. Not now"][..],
            "Turn on Daybreak for this chat?",
        ),
        (
            ProviderKind::Claude,
            CLAUDE_DEFAULT,
            &[
                "1. Default (recommended) ✔",
                "2. Opus 5.6",
                "3. Fable 5.2",
                "4. Sonnet 5.6",
                "5. Haiku 5.5",
            ][..],
            "Your pick is the default for new sessions. For other models, use --model.",
        ),
        (
            ProviderKind::Antigravity,
            orchestrator.as_str(),
            agy,
            "Switch Model",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        for thread in [false, true] {
            let id = 86_033_000 + offset as u64 * 4 + u64::from(thread);
            let parent = thread.then_some(id + 1);
            provider_desk(
                Some(provider.clone()),
                HerdrCore,
                (id, parent),
                false,
                async |desk| {
                    desk.core.world().sessions[0].report("idle");
                    if !thread {
                        desk.tick().await;
                    }
                    {
                        let mut host = desk.core.world();
                        host.sessions[0].screen = if thread {
                            screen.replace("\n↓\n", "\n").replace(
                                "navigate  ←/→ effort  enter select  esc go back",
                                "Navigate  ←/→ Effort  enter Select  esc Go Back",
                            )
                        } else {
                            screen.to_owned()
                        };
                        host.on_key = Some(Box::new(move |session, _| {
                            if thread {
                                session.screen.clear();
                            }
                        }));
                    }
                    desk.tick().await;
                    let card = desk.shown(1).await;
                    let held = super::super::session_choice::waiting(&desk.rig.shared, id).await;
                    assert_eq!(held, Ok(None));
                    let displayed = buttons(&card);
                    assert_eq!(
                        displayed.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(),
                        labels
                    );
                    assert!(card.to_string().contains(description), "{card}");
                    assert!(desk.keys().is_empty());
                    let last = labels.len() - 1;
                    let mut keys = vec![labels.len().to_string()];
                    if provider == ProviderKind::Antigravity {
                        let moved = screen
                            .replace("> Gemini Neon", "  Gemini Neon")
                            .replace("> Orchestrator", "  Orchestrator")
                            .replace("  Gemini Hydrogen", "> Gemini Hydrogen");
                        desk.core.world().sessions[0].screen = moved;
                        desk.core.world().incomplete_screen = true;
                        desk.tick().await;
                        desk.tick().await;
                        keys = ["down", "down", "down", "enter"].map(String::from).to_vec();
                    }
                    let (a, b) =
                        tokio::join!(desk.press(1, &card, last), desk.press(1, &card, last));
                    assert_ne!(a, b);
                    if thread {
                        desk.closed_with(1, "앞 메뉴가 닫혔어요").await;
                    } else {
                        desk.closed_with(1, "결과를 확인하지 못했어요").await;
                    }
                    desk.tick().await;
                    assert!(!desk.press(1, &card, 0).await);
                    desk.core.world().sessions[0].screen.clear();
                    desk.tick().await;
                    assert_eq!(desk.keys(), keys);
                    assert_eq!(desk.posts(), 1);
                    if provider == ProviderKind::Antigravity {
                        desk.core.world().sessions[0].screen = screen.to_owned();
                        desk.tick().await;
                        let card = desk.shown(2).await;
                        desk.core.world().sessions[0].screen =
                            format!("{screen}\nSelect login method:\n> 1. Continue with Google");
                        assert!(desk.press(2, &card, 2).await);
                        desk.closed_with(2, "물음이 바뀌었어요").await;
                        assert_eq!(desk.keys(), keys);
                    }
                },
            );
        }
    }
}

#[cfg(unix)]
const CLAUDE_LIMIT: &str = r#"  What do you want to do?

  ❯ 1. Stop and wait for limit to reset
    2. Usage credit requests are turned off for your organization.

  enter to confirm · esc to cancel"#;

#[cfg(unix)]
const CLAUDE_PAUSED: &str = r#"  Session paused

  Fable 5.2's safeguards flagged this message. Our intentionally broad safeguards allow us to
  deliver more capabilities faster, but can sometimes flag legitimate coding and cybersecurity
  tasks. You can learn more: https://support.claude.com/en/articles/15363606

  Details: `[cyber]`

  ❯ 1. Switch to Opus 4.8
    2. Edit prompt and retry with Fable 5.2

  enter to confirm · esc to cancel"#;

#[cfg(unix)]
#[test]
fn claude_limit_and_safeguard_dialogs_send_the_chosen_number_once_pg() {
    let host = crate::services::session_host::HostKind::HerdrCore;
    let paused = &[
        "1. Switch to Opus 4.8",
        "2. Edit prompt and retry with Fable 5.2",
    ][..];
    let limit = &["1. Stop and wait for limit to reset"][..];
    let flagged_session = CLAUDE_PAUSED.replace("flagged this message", "flagged this session");
    for (id, screen, labels, described, key) in [
        (
            86_032_828,
            r#"  What do you want to do?

  ❯ 1. Continue automatically
    2. Upgrade plan
    3. Wait here, then continue automatically

  enter to confirm · esc to cancel"#,
            &[
                "1. Continue automatically",
                "3. Wait here, then continue automatically",
            ][..],
            "2. Upgrade plan",
            "3",
        ),
        (
            86_032_826,
            r#"  You've hit your usage limit for the current model.
  You can continue with the fallback model until the limit resets.

  ❯ 1. Continue with the fallback model
    2. Wait until reset

  Enter to confirm · Esc to cancel"#,
            &["1. Continue with the fallback model", "2. Wait until reset"][..],
            "You've hit your usage limit for the current model.",
            "2",
        ),
        (
            86_032_832,
            r#"  What do you want to do?

  ❯ 1. Stop and wait for limit to reset
    2. Don’t continue automatically
    3. Upgrade your plan

  enter to confirm · esc to cancel"#,
            &[
                "1. Stop and wait for limit to reset",
                "2. Don’t continue automatically",
            ][..],
            "3. Upgrade your plan",
            "2",
        ),
        (
            86_032_834,
            r#"  What do you want to do?

  ❯ 1. Stop and wait for limit to reset
    2. Wait here, then continue automatically at Jan 5, 9am
    3. Upgrade your plan

  enter to confirm · esc to cancel"#,
            &[
                "1. Stop and wait for limit to reset",
                "2. Wait here, then continue automatically at Jan 5, 9am",
            ][..],
            "3. Upgrade your plan",
            "2",
        ),
        (86_032_820, CLAUDE_PAUSED, paused, "Details: `[cyber]`", "2"),
        (
            86_032_830,
            flagged_session.as_str(),
            paused,
            "Fable 5.2's safeguards flagged this session.",
            "2",
        ),
        (
            86_032_822,
            CLAUDE_LIMIT,
            limit,
            "2. Usage credit requests are turned off for your organization.",
            "1",
        ),
    ] {
        for (id, parent) in [(id, Some(id + 1)), (id + 100, None)] {
            on_desk(host, (id, parent), async |desk| {
                {
                    let mut world = desk.core.world();
                    world.sessions[0].screen = format!("❯ 고쳐 줘\n\n────\n{screen}");
                    world.on_key = Some(Box::new(|session, _| {
                        session.screen.clear();
                        session.report("idle");
                    }));
                }
                desk.ask("", "dialog open").await;
                let card = desk.shown(1).await;
                let held = super::super::session_choice::waiting(&desk.rig.shared, id).await;
                assert_eq!(held, Ok(None));
                assert_eq!(
                    buttons(&card)
                        .iter()
                        .map(|b| b.0.as_str())
                        .collect::<Vec<_>>(),
                    labels
                );
                assert!(card.to_string().contains(described), "{card}");
                let last = labels.len() - 1;
                let (a, b) = tokio::join!(desk.press(1, &card, last), desk.press(1, &card, last));
                assert_ne!(a, b);
                desk.closed_with(1, "앞 메뉴가 닫혔어요").await;
                desk.tick().await;
                assert!(!desk.press(1, &card, 0).await);
                assert_eq!(desk.keys(), [key]);
                assert_eq!(desk.posts(), 1);
            });
        }
    }
}

#[cfg(unix)]
#[test]
fn claude_dialog_needs_a_new_report_and_rechecks_before_delivery_pg() {
    let host = crate::services::session_host::HostKind::HerdrCore;
    on_desk(host, (86_032_824, None), async |desk| {
        desk.core.world().sessions[0].screen = CLAUDE_LIMIT.replace("2. Usage", "3. Usage");
        desk.ask("", "dialog open").await;
        let notice = desk.card(Method::POST, 1, "").await;
        assert!(buttons(&notice).is_empty());
        assert!(notice.to_string().contains("터미널에서"));
        assert!(!notice.to_string().contains("Usage credit"));
        desk.core.world().sessions[0].screen = CLAUDE_LIMIT.replace(
            "Usage credit requests are turned off for your organization.",
            "Switch to a paid account to continue automatically",
        );
        desk.ask("", "dialog open").await;
        let card = desk.shown(2).await;
        let labels: Vec<_> = buttons(&card).into_iter().map(|b| b.0).collect();
        assert_eq!(labels, ["1. Stop and wait for limit to reset"]);
        desk.core.world().sessions[0].screen = CLAUDE_PAUSED.to_owned();
        desk.tick().await;
        assert!(desk.press(2, &card, 0).await);
        desk.closed_with(2, "물음이 바뀌었어요").await;
        assert!(desk.keys().is_empty());
        assert_eq!(desk.posts(), 2);
    });
}

#[cfg(unix)]
#[test]
fn screen_only_commands_have_no_permission_buttons_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_009, None), async |desk| {
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let notice = desk.card(Method::POST, 1, "!stop").await;
        assert!(buttons(&notice).is_empty());
        assert!(notice.to_string().contains("터미널"));
        assert!(desk.keys().is_empty());
    });
}

#[cfg(unix)]
#[test]
fn terminal_wins_during_claim_pg() {
    let kind = crate::services::session_host::HostKind::Rex;
    on_desk(kind, (86_030_010, None), async |desk| {
        desk.folder().await;
        let card = desk.shown(1).await;
        desk.core.world().missed_status = Some("idle");
        assert!(desk.press(1, &card, 1).await);
        let result = desk.disabled(1).await;
        assert!(desk.keys().is_empty());
        assert!(result.to_string().contains("보내지 않았어요"));
    });
}

#[cfg(unix)]
#[test]
fn working_is_not_tool_proof_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_011, None), async |desk| {
        desk.folder().await;
        let card = desk.shown(1).await;
        assert!(desk.press(1, &card, 1).await);
        let result = desk.disabled(1).await;
        assert_eq!(desk.keys(), ["esc"]);
        let text = result.to_string();
        assert!(text.contains("창이 닫혔어요") && text.contains("결과를 확인하지 못했어요"));
        assert!(!text.contains("허용했어요"));
    });
}

#[cfg(unix)]
#[test]
fn forbidden_does_not_settle_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_012, None), async |desk| {
        desk.folder().await;
        let old = desk.shown(1).await;
        desk.discord.lock().unwrap().patch = Some(Code::FORBIDDEN);
        desk.folder().await;
        let next = desk.shown(2).await;
        assert!(desk.order(1, "창이 닫혔어요", 2));
        assert!(
            buttons(&desk.disabled(1).await)
                .iter()
                .all(|button| button.2)
        );
        assert!(!desk.press(1, &old, 1).await);
        assert!(buttons(&next).iter().any(|button| !button.2));
    });
}

#[cfg(unix)]
#[test]
fn ended_block_retires_the_last_permission_pg() {
    let kind = crate::services::session_host::HostKind::Rex;
    on_desk(kind, (86_030_013, None), async |desk| {
        desk.folder().await;
        let old = desk.shown(1).await;
        desk.core.world().sessions[0].ended_in_open_block = true;
        desk.tick().await;
        desk.disabled(1).await;
        assert!(!desk.press(1, &old, 1).await);
        assert_eq!(desk.posts(), 1);
    });
}

#[cfg(unix)]
#[test]
fn edit_contents_are_not_public_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_014, None), async |desk| {
        let private = "confidential-patient";
        let input = json!({"tool_input":{"file_path":"private-dir/contacts.txt","old_string":private,"new_string":"removed"},"permission_reason":private});
        let hook = desk.permission("Edit", input);
        let card = desk.shown(1).await;
        let stored: String =
            sqlx::query_scalar("SELECT value FROM kv_meta WHERE key LIKE 'session_choice:%'")
                .fetch_one(desk.rig.pool())
                .await
                .unwrap();
        assert!(card.to_string().contains("contacts.txt"));
        assert!(!stored.contains(private));
        assert!(
            desk.sent
                .borrow()
                .iter()
                .all(|(_, _, body)| !body.to_string().contains(private))
        );
        let labels: Vec<_> = buttons(&card).into_iter().map(|button| button.0).collect();
        assert_eq!(labels, ["이번 한 번 허용", "거절"]);
        assert!(!stored.contains("private-dir") && !stored.contains("removed"));
        assert!(
            card.to_string()
                .contains("실행 컴퓨터의 창에서 볼 수 있어요")
        );
        assert!(desk.press(1, &card, 0).await);
        assert_eq!(
            hook.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
            "allow"
        );
    });
}

#[cfg(unix)]
#[test]
fn crash_after_post_leaves_no_active_buttons_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_015, None), async |desk| {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        desk.discord.lock().unwrap().hold = Some((entered.clone(), release.clone()));
        desk.folder().await;
        await_within(entered.notified(), WAIT_CAP).await;
        desk.stop().await;
        let post = desk.card(Method::POST, 1, "workspace").await;
        release.notify_one();
        assert!(buttons(&post).iter().all(|button| button.2));
        assert!(post.to_string().contains("터미널에서 답해 주세요"));
    });
}

#[cfg(unix)]
#[test]
fn a_stopped_channel_retires_its_choices_pg() {
    use super::super::watch::supervisor::tests::LiveSupervisor;
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_016, None), async |desk| {
        let _screen = crate::config::session_hosts::screen_test_support::Screen::new([(
            desk.rig.channel.get(),
            "claude",
        )]);
        let supervisor = LiveSupervisor::new(
            desk.rig.shared.clone(),
            ProviderKind::Claude,
            desk.rig.channel.get(),
        );
        desk.core.world().sessions[0].cwd = json!("/tmp/workspace");
        desk.core.world().sessions[0].ask("permission", "trust this folder");
        supervisor.tick().await;
        let posted = desk.card(Method::POST, 1, "").await;
        assert!(posted.to_string().contains("workspace"), "{posted}");
        let old = desk.shown(1).await;
        drop(supervisor);
        desk.closed_with(1, "더 확인할 수 없어").await;
        assert_eq!(desk.posts(), 1);
        assert!(!desk.press(1, &old, 1).await);
        assert!(desk.keys().is_empty());
    });
}

#[cfg(unix)]
#[test]
fn a_failed_command_can_be_asked_again_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_017, None), async |desk| {
        let input = json!({"tool_input":{"command":"make"}});
        let first = desk.permission("Bash", input.clone());
        let old = desk.shown(1).await;
        assert!(desk.press(1, &old, 0).await);
        assert_eq!(
            first.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
            "allow"
        );
        let failed = json!({"tool_input":{"command":"make"},"error":"Exit code 1"});
        desk.hook("PostToolUseFailure", "Bash", Some("t1"), failed)
            .await;
        let second = desk.permission("Bash", input);
        let new = desk.shown(2).await;
        assert!(!desk.press(2, &old, 0).await);
        assert!(desk.press(2, &new, 1).await);
        assert_eq!(
            second.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
            "deny"
        );
        assert!(desk.keys().is_empty());
    });
}

#[cfg(unix)]
#[test]
fn a_host_that_misses_the_last_check_reopens_the_card_pg() {
    let kind = crate::services::session_host::HostKind::Rex;
    for (id, disconnect) in [(86_030_018, true), (86_030_019, false)] {
        on_desk(kind, (id, Some(86_030_020)), async |desk| {
            desk.folder().await;
            let old = desk.shown(1).await;
            desk.core.world().after_status = Some(if disconnect {
                |host| host.down = true
            } else {
                |host| host.status_unavailable = true
            });
            assert!(desk.press(1, &old, 1).await);
            let edit = desk.card(Method::PATCH, 1, "보내지").await;
            assert!(desk.keys().is_empty());
            assert!(edit.to_string().contains("다시 눌러 주세요"), "{edit}");
            desk.core.reachable(true);
            desk.core.world().status_unavailable = false;
            let reopened = desk.shown(1).await;
            assert!(!desk.press(1, &old, 1).await);
            assert!(desk.press(1, &reopened, 1).await);
            await_within(desk.keyed.notified(), WAIT_CAP).await;
            desk.closed_with(1, "거절").await;
            assert_eq!(desk.keys(), ["escape"]);
        });
    }
}

#[cfg(unix)]
#[test]
fn partial_tool_details_allow_refusal_without_disclosing_inputs_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_021, None), async |desk| {
        let private = "confidential-patient";
        for (id, tool, input) in [
            (
                1,
                "Write",
                json!({"file_path":"contacts.txt","content":private}),
            ),
            (
                2,
                "WebFetch",
                json!({"url":format!("https://example.invalid/?q={private}"),"prompt":private}),
            ),
            (
                3,
                "mcp__desk__lookup",
                json!({"query":private,"description":"고객 조회"}),
            ),
            (
                4,
                "mcp__github__create_pull_request_review",
                json!({"body":private}),
            ),
            (
                5,
                "Write",
                json!({"file_path":"session_lifecycle_transition_tests.rs","content":private}),
            ),
        ] {
            let hook = desk.permission(tool, json!({"tool_input":input}));
            let card = desk.shown(id).await;
            assert!(card.to_string().contains(tool));
            if id == 3 {
                assert!(
                    card.to_string()
                        .contains("하려던 일 · mcp__desk__lookup · 고객 조회")
                );
            }
            if id == 5 {
                assert!(
                    card.to_string()
                        .contains("session_lifecycle_transition_tests.rs")
                );
            }
            let labels: Vec<_> = buttons(&card).into_iter().map(|b| b.0).collect();
            assert_eq!(labels, ["이번 한 번 허용", "거절"]);
            assert!(
                card.to_string()
                    .contains("실행 컴퓨터의 창에서 볼 수 있어요")
            );
            let stored: String =
                sqlx::query_scalar("SELECT value FROM kv_meta WHERE key LIKE 'session_choice:%'")
                    .fetch_one(desk.rig.pool())
                    .await
                    .unwrap();
            assert!(!stored.contains(private));
            assert!(
                desk.sent
                    .borrow()
                    .iter()
                    .all(|(_, _, body)| !body.to_string().contains(private))
            );
            assert!(desk.press(id, &card, 1).await);
            assert_eq!(
                hook.await.unwrap()["hookSpecificOutput"]["decision"]["behavior"],
                "deny"
            );
            desk.closed_with(id, "거절").await;
        }
    });
}

#[cfg(unix)]
async fn retire_question(desk: &Desk<'_>) {
    desk.core.world().sessions[0].report("idle");
    desk.tick().await;
    let settled = async {
        while !crate::db::postgres::shared_config::choices(desk.rig.pool())
            .await
            .unwrap()
            .is_empty()
        {
            tokio::task::yield_now().await;
        }
    };
    await_within(settled, WAIT_CAP).await;
}

#[cfg(unix)]
pub fn an_archived_choice_waits_for_its_thread_to_reopen_pg(handle: GatewayEvent) {
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    use crate::services::session_host::HostKind;
    use poise::serenity_prelude::FullEvent;

    on_desk(
        HostKind::HerdrCore,
        (86_031_102, Some(86_031_103)),
        async |desk| {
            let (proxy, url, server) =
                discord_mock::start(discord_mock::DiscordMockState::new()).await;
            let ctx = discord_mock::serenity_context(proxy, url).await;
            let data = Data {
                shared: desk.rig.shared.clone(),
                provider: ProviderKind::Claude,
                token: String::new(),
            };
            let mut attempts = desk.discord.lock().unwrap().patches.subscribe();
            desk.discord.lock().unwrap().patch = Some(Code::BAD_REQUEST);
            desk.folder().await;
            await_within(attempts.changed(), WAIT_CAP).await.unwrap();
            let new = serde_json::from_value(json!({
                "id":desk.rig.channel.to_string(),"guild_id":"12","parent_id":"86031103",
                "type":11,"name":"desk","thread_metadata":{"archived":false,"auto_archive_duration":60}
            })).unwrap();
            let event = FullEvent::ThreadUpdate { old: None, new };
            handle(&ctx, &event, &data).await.unwrap();
            let card = desk.shown(1).await;
            let checked = Arc::new(Notify::new());
            desk.discord.lock().unwrap().archive_after_read = Some(checked.clone());
            assert!(desk.press(1, &card, 1).await);
            await_within(checked.notified(), WAIT_CAP).await;
            assert!(desk.keys().is_empty());
            {
                let mut discord = desk.discord.lock().unwrap();
                discord.archive_after_read = None;
                discord.archived = false;
            }
            handle(&ctx, &event, &data).await.unwrap();
            await_within(desk.keyed.notified(), WAIT_CAP).await;
            desk.closed_with(1, "거절").await;
            assert_eq!(desk.keys(), ["esc"]);
            assert_eq!(desk.posts(), 1);
            server.abort();
        },
    );
}

#[cfg(unix)]
#[test]
fn a_closed_choice_in_a_deleted_or_archived_thread_needs_no_further_edit_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    for (channel, code) in [
        (86_030_022, Code::NOT_FOUND),
        (86_031_101, Code::BAD_REQUEST),
    ] {
        on_desk(kind, (channel, Some(86_030_023)), async |desk| {
            desk.folder().await;
            let old = desk.shown(1).await;
            let attempts = desk.discord.lock().unwrap().patches.subscribe();
            let before = *attempts.borrow();
            desk.discord.lock().unwrap().patch = Some(code);
            retire_question(desk).await;
            assert_eq!(*attempts.borrow() - before, 1, "{code}");
            assert!(!desk.press(1, &old, 1).await);
            assert!(
                !desk
                    .sent
                    .borrow()
                    .iter()
                    .any(|(how, _, body)| *how == Method::PATCH
                        && body.to_string().contains("창이 닫혔어요"))
            );
        });
    }
    on_desk(kind, (86_031_104, Some(86_030_023)), async |desk| {
        let mut attempts = desk.discord.lock().unwrap().patches.subscribe();
        desk.discord.lock().unwrap().patch = Some(Code::BAD_REQUEST);
        desk.folder().await;
        await_within(attempts.changed(), WAIT_CAP).await.unwrap();
        retire_question(desk).await;
        assert_eq!(*attempts.borrow(), 1);
    });
}

#[cfg(unix)]
#[test]
fn a_failed_save_recovers_the_original_permission_card_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_024, None), async |desk| {
        sqlx::raw_sql(
            "CREATE SEQUENCE card_save;
            ALTER TABLE kv_meta ADD CONSTRAINT first_save_fails
            CHECK (NOT starts_with(key, 'session_choice:') OR nextval('card_save') > 1) NOT VALID",
        )
        .execute(desk.rig.pool())
        .await
        .unwrap();
        desk.folder().await;
        let posted = desk.card(Method::POST, 1, "workspace").await;
        assert!(buttons(&posted).iter().all(|b| b.2));
        let saved = desk.shown(1).await;
        assert_eq!(desk.posts(), 1);
        assert!(desk.press(1, &saved, 1).await);
        await_within(desk.keyed.notified(), WAIT_CAP).await;
        desk.closed_with(1, "거절").await;
        assert_eq!(desk.keys(), ["esc"]);
    });
}

#[cfg(unix)]
#[test]
fn codex_permission_without_options_waits_for_terminal_input_pg() {
    provider_desk(
        Some(ProviderKind::Codex),
        crate::services::session_host::HostKind::HerdrCore,
        (86_032_402, None),
        false,
        async |desk| {
            desk.ask("permission", "").await;
            let card = desk.card(Method::POST, 1, "").await;
            let shown = card.to_string();
            assert!(shown.contains("Codex"), "{card}");
            assert!(buttons(&card).is_empty());
            assert!(desk.keys().is_empty());
            assert!(shown.contains("터미널") && shown.contains("권한"), "{card}");
            assert!(shown.contains("멈췄어요"), "{card}");
        },
    );
}

const FINAL_ANSWERS: [(&str, &str, &str); 8] = [
    (
        "SECRET 통과했나요?\n네, 통과했습니다.",
        "not_question",
        "not_closing",
    ),
    (
        "SECRET 끝났나요? 끝났습니다.",
        "not_question",
        "not_closing",
    ),
    ("SECRET 작업을 마쳤습니다.", "not_question", "no_question"),
    (
        "SECRET 확인 결과입니다.\n- 이상 없음",
        "not_question",
        "no_question",
    ),
    ("SECRET 파일을 삭제할까요?", "rule_skip", "danger"),
    ("SECRET 주문을 진행할까요?", "rule_skip", "danger"),
    ("SECRET 이름이 맞나요?", "attached", "yes_no"),
    (
        "1. SECRET 하나\n2. SECRET 둘\n골라 주세요.",
        "attached",
        "numbered",
    ),
];

fn capture_decisions() -> (CapturingWriter, tracing::subscriber::DefaultGuard) {
    let writer = CapturingWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_level(false)
        .with_writer(writer.clone())
        .with_env_filter(crate::logging::DEFAULT_TRACING_DIRECTIVE)
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    (writer, tracing::subscriber::set_default(subscriber))
}

async fn classify_answer(
    agent: &str,
    provider: &ProviderKind,
    text: &str,
    decide: impl AsyncFn(&Value) -> Result<Value, String>,
) -> Option<Vec<String>> {
    let (answers, _) = attached_answer(agent, provider, text, decide).await?;
    Some(answers.into_iter().map(|(_, text)| text).collect())
}

async fn attached_answer(
    agent: &str,
    provider: &ProviderKind,
    text: &str,
    decide: impl AsyncFn(&Value) -> Result<Value, String>,
) -> Option<(Vec<auto::Choice>, String)> {
    let decision = match auto::excluded(text) {
        Some(skip) => skip,
        None => auto::classify(agent, text, decide).await,
    };
    auto::record(agent, provider.as_str(), &decision);
    decision.2
}

fn verdict(body: &Value, kind: &str, offered: &[&str]) -> Result<Value, String> {
    let options = body["options"].as_array().unwrap();
    let plain = |s: &str| s.replace("**", "");
    let wanted = plain(&offered.join(" / "));
    let answer = if options[0][0] == "1" {
        let found = options
            .iter()
            .find(|x| plain(x[1].as_str().unwrap()) == wanted);
        found.map_or("없음", |x| x[0].as_str().unwrap())
    } else {
        kind
    };
    Ok(json!({"answer":answer,"probabilities":{(answer):0.9}}))
}

async fn answer_labels(
    agent: &str,
    text: &str,
    decide: impl AsyncFn(&Value) -> Result<Value, String>,
) -> Vec<String> {
    let (answers, question) = attached_answer(agent, &ProviderKind::Claude, text, decide)
        .await
        .unwrap_or_else(|| panic!("{text}"));
    assert!(text.lines().any(|line| line.trim() == question), "{text}");
    shown_lines(&answers, &question).split_off(1)
}

fn shown_lines(answers: &[auto::Choice], question: &str) -> Vec<String> {
    let shown = auto::snapshot(answers, Some(question), chrono::Utc::now());
    shown["createSurface"]["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["text"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn answer_buttons_60() {
    let rules = async |text: &str| {
        classify_answer(
            "family-trip",
            &ProviderKind::Claude,
            text,
            async |_| unreachable!(),
        )
        .await
    };
    let question = "어느 쪽으로 할까요?";
    let choices = format!("1. 하나\n2. 둘\n{question}");
    assert_eq!(rules(&choices).await.unwrap(), ["하나", "둘"]);
    let summary =
        "몇 가지를 정리했어요.\n1. 설정을 바꿨어요\n2. 시험을 더했어요\n이대로 진행할까요?";
    assert_eq!(rules(summary).await.unwrap(), ["네", "아니요"]);
    assert_eq!(rules(question).await, None);
    for action in ["삭제", "결제", "보내기", "공개"] {
        assert_eq!(rules(&format!("{action}\n{choices}")).await, None);
    }
    let rows: Vec<(String, String, String, f64)> =
        serde_json::from_str(include_str!("../../../../tests/fixtures/answers_60.json")).unwrap();
    assert_eq!(rows.len(), 60);
    let mut hits = 0;
    let mut skipped = 0;
    for (expected, text, label, probability) in rows {
        let buttons = attached_answer(
            "ch-pd",
            &ProviderKind::Claude,
            &text,
            async |body: &Value| {
                assert_eq!(body["state"], text);
                let options = body["options"].as_array().unwrap();
                let size = |x: &&Value| x[1].as_str().unwrap().matches(" / ").count();
                let answer = match expected.as_str() {
                    _ if options[0][0] != "1" => label.as_str(),
                    "목록" => options.iter().max_by_key(size).unwrap()[0]
                        .as_str()
                        .unwrap(),
                    _ => "없음",
                };
                Ok(json!({"answer":answer,"probabilities":{(answer):probability}}))
            },
        )
        .await;
        if expected == "생략" {
            assert_eq!(buttons, None, "{text}");
            skipped += 1;
        } else if let Some((answers, question)) = buttons {
            let snapshot = auto::snapshot(&answers, Some(&question), chrono::Utc::now());
            let answers: Vec<_> = answers.into_iter().map(|(_, text)| text).collect();
            if expected == "예아니오" {
                assert_eq!(answers, ["네", "아니요"]);
            } else {
                assert!(answers.len() >= 2 && answers.iter().all(|s| text.contains(s)));
            }
            discord_a2ui::card(
                &Surface::publication(&snapshot).unwrap(),
                &answer_token(8),
                1,
                Phase::Live,
            )
            .unwrap();
            hits += 1;
        }
    }
    assert_eq!(skipped, 20);
    assert!(hits >= 36);
    let missed: Vec<(String, String, Vec<String>)> = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/answers_missed.json"
    ))
    .unwrap();
    for (kind, text, offered) in missed {
        let offered: Vec<&str> = offered.iter().map(String::as_str).collect();
        let got = classify_answer("ch-pd", &ProviderKind::Claude, &text, async |body| {
            verdict(body, &kind, &offered)
        })
        .await;
        assert_eq!(got.unwrap_or_default(), offered, "{text}");
    }
    let (writer, _guard) = capture_decisions();
    let check = |ai: &str, kind: &str, route: &str, result: &str, reason: &str| {
        let log = String::from_utf8(std::mem::take(&mut *writer.0.lock().unwrap())).unwrap();
        assert_eq!(
            log.trim(),
            format!(
                "answer_button_decision ai={ai} channel_kind={kind} route={route} result={result} reason={reason}"
            )
        );
    };
    let agent = "ch-SECRET-123456789";
    let text = "SECRET 이름이 맞나요?";
    for (label, probability, result, reason) in [
        ("예아니오", 0.6, "attached", "yes_no"),
        ("없음", 0.9, "not_question", "no_question"),
        ("되돌리기 어려운 승인", 0.9, "irreversible", "approval"),
        ("예아니오", 0.59, "low_probability", "below_threshold"),
        ("직접", 0.9, "rule_skip", "free_text"),
        ("목록", 0.9, "rule_skip", "missing_numbered"),
        ("SECRET", 0.9, "error", "invalid_reply"),
    ] {
        let reply = json!({"answer":label,"probabilities":{(label):probability},"raw":"SECRET"});
        let buttons = classify_answer(agent, &ProviderKind::Claude, text, async |_| {
            Ok(reply.clone())
        })
        .await;
        assert_eq!(buttons.is_some(), result == "attached");
        check("claude", "work", "classifier", result, reason);
    }
    for (reply, reason) in [
        (Err("SECRET offline".to_owned()), "api"),
        (Ok(json!({"answer":"예아니오"})), "invalid_reply"),
    ] {
        assert!(
            classify_answer(agent, &ProviderKind::Codex, text, async |_| reply.clone())
                .await
                .is_none()
        );
        check("codex", "work", "classifier", "error", reason);
    }
    assert!(
        classify_answer(agent, &ProviderKind::Antigravity, text, async |_| {
            std::future::pending().await
        })
        .await
        .is_none()
    );
    check("antigravity", "work", "classifier", "timeout", "deadline");

    for (prompt, result, reason) in FINAL_ANSWERS {
        let buttons = classify_answer(
            "family-SECRET",
            &ProviderKind::Codex,
            prompt,
            async |_| unreachable!(),
        )
        .await;
        assert_eq!(buttons.is_some(), result == "attached");
        check("codex", "other", "rules", result, reason);
    }
    let private = ProviderKind::Unsupported("SECRET".into());
    assert!(
        classify_answer("family-SECRET", &private, text, async |_| unreachable!())
            .await
            .is_some()
    );
    check("other", "other", "rules", "attached", "yes_no");
    for (prompt, result, reason) in [
        ("SECRET 맞나요? 진행할까요？", "rule_skip", "many_questions"),
        ("SECRET 가능합니까?", "rule_skip", "not_single"),
        (
            "SECRET 결정 포럼에서 정할까요?",
            "rule_skip",
            "not_candidate",
        ),
        (
            "SECRET 맞나요?\n기록 1\n기록 2",
            "not_question",
            "not_closing",
        ),
        ("`SECRET 맞나요?`", "not_question", "no_question"),
    ] {
        assert!(
            classify_answer(
                "family-SECRET",
                &ProviderKind::Codex,
                prompt,
                async |_| unreachable!()
            )
            .await
            .is_none()
        );
        check("codex", "other", "rules", result, reason);
    }
    for agent in ["claude", "codex", "antigravity", "codex-e2e"] {
        let text = "SECRET 배포 순서를 확정해 주시면 이어서 하겠습니다.";
        let reply = json!({"answer":"예아니오","probabilities":{"예아니오":0.9}});
        let got = classify_answer(agent, &ProviderKind::Codex, text, async |_| {
            Ok(reply.clone())
        })
        .await;
        assert_eq!(got.unwrap(), ["네", "아니요"]);
        check("codex", "test", "classifier", "attached", "yes_no");
        let text = "SECRET 파일을 삭제할까요?";
        let got = classify_answer(agent, &ProviderKind::Codex, text, async |_| unreachable!());
        assert_eq!(got.await, None);
        check("codex", "test", "classifier", "rule_skip", "danger");
    }
    for (prompt, result, reason) in [
        ("SECRET 평서문입니다.", "not_question", "no_question"),
        (
            "SECRET 결정 포럼에 올렸습니다. 진행할까요?",
            "rule_skip",
            "not_candidate",
        ),
    ] {
        assert!(
            classify_answer(
                agent,
                &ProviderKind::Claude,
                prompt,
                async |_| unreachable!()
            )
            .await
            .is_none()
        );
        check("claude", "work", "classifier", result, reason);
    }
    for (prompt, label, expected) in [
        (
            "**정해 주실 것: 열쇠를 바꿀까요?**\n\n**다른 진행**\n- 기록 1\n- 기록 2\n\n이어서 하겠습니다.",
            "예아니오",
            vec!["네", "아니요"],
        ),
        (
            "세 곳을 묶어 고치는 것을 추천합니다. 진행하라고 하시면 시작하겠습니다.",
            "예아니오",
            vec!["네", "아니요"],
        ),
        (
            "1. **경고:** 원인 고치기\n2. **검색:** 시험하기\n\n하고 싶은 번호를 말씀해 주시면 시작할게요.\n\n알림도 확인했어요.\n모두 닫았어요.",
            "목록",
            vec!["경고: 원인 고치기", "검색: 시험하기"],
        ),
        (
            "1. **/target\n2. /target\n어느 쪽으로 할까요?",
            "목록",
            vec!["**/target", "/target"],
        ),
        (
            "- **가져올 것 ①:** 열쇠 나누기\n- **안 맞는 것:** 자체 서버\n- **가져올 것 ②:** 지적 세기\n\n추천 순서는 ②, ①이에요. 진행할 번호를 알려 주시면 시작할게요.",
            "목록",
            vec!["①", "②"],
        ),
        (
            "저장 방식은 두 가지예요.\n\n- **메모리:** 빠릅니다\n- **디스크:** 오래 남습니다\n\n둘 중 어느 쪽으로 할지 알려 주세요.",
            "목록",
            vec!["메모리: 빠릅니다", "디스크: 오래 남습니다"],
        ),
        (
            "한 일\n- 원인 찾기\n- 시험 더하기\n\n캐시를 메모리와 디스크 중 어디에 둘지 정해 주시면 이어서 하겠습니다.",
            "목록",
            vec!["메모리", "디스크"],
        ),
        (
            "'지금 방식 유지'와 '새 방식' 중에서 골라 주세요.\n\n시험은 마쳤습니다.\n기록도 남겼습니다.",
            "목록",
            vec!["지금 방식 유지", "새 방식"],
        ),
        (
            "여행지는 셋으로 좁혔습니다.\n- **제주:** 비행기로 한 시간\n- **강릉:** 기차로 두 시간\n- **부산:** 기차로 세 시간\n\n어디로 할까요?",
            "목록",
            vec![
                "제주: 비행기로 한 시간",
                "강릉: 기차로 두 시간",
                "부산: 기차로 세 시간",
            ],
        ),
        (
            "파랑, 초록, 회색 중 하나로 정해 주시면 됩니다.",
            "목록",
            vec!["파랑", "초록", "회색"],
        ),
        (
            "소리와 진동, 어느 쪽이 좋은지 알려 주세요.",
            "목록",
            vec!["소리", "진동"],
        ),
        (
            "- 오전\n- 오후\n원하는 시간을 골라 줘.",
            "목록",
            vec!["오전", "오후"],
        ),
        (
            "설정을 여시면 보입니다.\n시험은 마쳤습니다.\n\n- 아침\n- 저녁\n원하는 시간을 골라 줘.",
            "목록",
            vec!["아침", "저녁"],
        ),
        (
            "저장할 곳은 둘이에요.\n\n메모리와 디스크 중 하나를 골라 줘.",
            "목록",
            vec!["메모리", "디스크"],
        ),
        (
            "방법을 정해 주시면 진행할게요.\n\n- 오늘 배포\n- 내일 배포\n\n추천은 내일이에요.\n기록은 남겼습니다.",
            "목록",
            vec!["오늘 배포", "내일 배포"],
        ),
        (
            "한 일\n- 원인 찾기\n- 시험 더하기\n\n오전에 배포할지 오후에 배포할지 알려 주세요.",
            "목록",
            vec!["오전", "오후"],
        ),
        (
            "- 메모리\n  - 빠름\n- 디스크\n- 둘 다\n\n어느 쪽으로 할지 알려 주세요.",
            "목록",
            vec!["메모리", "디스크", "둘 다"],
        ),
        (
            "1. 원인 찾기\n2. 시험 더하기\n\n캐시를 메모리와 디스크 중 어디에 둘지 정해 주세요.",
            "목록",
            vec!["메모리", "디스크"],
        ),
        (
            "제주도 여행과 등산 중 어느 쪽이 좋을까요?",
            "목록",
            vec!["제주도 여행", "등산"],
        ),
        (
            "작은 화면과 태블릿 중 어느 쪽이 좋을까요?",
            "목록",
            vec!["작은 화면", "태블릿"],
        ),
        (
            "로컬 디스크와 메모리 중 어디에 둘지 정해 주세요.",
            "목록",
            vec!["로컬 디스크", "메모리"],
        ),
        (
            "메모리, 디스크와 원격 중 어디에 둘지 정해 주세요.",
            "목록",
            vec!["메모리", "디스크", "원격"],
        ),
        (
            "강릉과 전주 둘 중 어느 쪽으로 할까요?",
            "목록",
            vec!["강릉", "전주"],
        ),
        (
            "'지금 방식 유지'와 '새 방식' 중에서 골라 주세요.\n\n참고로 빌드, 린트, 단위 시험, 통합 시험, 문서 확인, 배포 점검은 마쳤습니다.",
            "목록",
            vec!["지금 방식 유지", "새 방식"],
        ),
        (
            "보관 기간은 7일과 30일 중 어느 쪽으로 할까요? 적용 대상, 안내 문구, 화면 이름, 시행 시점, 공지 채널, 담당자도 함께 알려 주시면 반영하겠습니다.",
            "목록",
            vec!["7일", "30일"],
        ),
        (
            "**오전**에 배포할지 **오후**에 배포할지 알려 주세요.",
            "목록",
            vec!["오전", "오후"],
        ),
        (
            "1. 조사 완료\n2. 문서 정리\n3. 시험 추가\n완료한 항목은 빼고 골라 주세요.",
            "목록",
            vec!["문서 정리", "시험 추가"],
        ),
        (
            "1번 수정으로 끝낼까요? 아니면 캐시와 DB 중 어디를 먼저 볼까요?",
            "목록",
            vec!["캐시", "DB"],
        ),
    ] {
        let labels =
            answer_labels(agent, prompt, async |body| verdict(body, label, &expected)).await;
        assert_eq!(labels, expected, "{prompt}");
    }
    for (prompt, listed) in [
        (
            "- 원인을 고쳤습니다\n- 시험을 더했습니다\n\n어느 쪽으로 할지 알려 주세요.",
            ["원인을 고쳤습니다", "시험을 더했습니다"],
        ),
        (
            "- [ ] 원인 찾기\n- [x] 시험 더하기\n\n어느 쪽으로 할지 알려 주세요.",
            ["[ ] 원인 찾기", "[x] 시험 더하기"],
        ),
        (
            "한 일\n- 기록 정리\n- 시험 추가\n\n다음 회의 방식을 골라 주세요.",
            ["없는 보기", "지어낸 보기"],
        ),
    ] {
        let got = classify_answer(agent, &ProviderKind::Claude, prompt, async |body| {
            verdict(body, "목록", &listed)
        })
        .await;
        assert_eq!(got, None, "{prompt}");
    }
    let unsure = classify_answer(
        agent,
        &ProviderKind::Claude,
        "- 오전\n- 오후\n시간을 골라 줘.\n\n- 소리\n- 진동\n알림을 골라 줘.",
        async |body| {
            let answer = if body["options"][0][0] == "1" {
                "1"
            } else {
                "목록"
            };
            let sure = if answer == "1" { 0.57 } else { 0.9 };
            Ok(json!({"answer":answer,"probabilities":{(answer):sure}}))
        },
    )
    .await;
    assert_eq!(unsure, None);
}

#[tokio::test]
async fn finished_item_is_not_a_choice() {
    let prompt =
        "① 조사 완료\n② 문서 정리\n③ 시험 추가\n다음에 할 일은 ②와 ③ 중에서 번호를 골라 주세요.";
    let items = classify_answer(
        "family-trip",
        &ProviderKind::Claude,
        prompt,
        async |_| unreachable!(),
    )
    .await;
    assert_eq!(items.unwrap(), ["②", "③"]);
}

#[tokio::test]
async fn choose_a_time_instead_of_a_check_result() {
    let prompt = "점검 결과\n1. 빌드 성공\n2. 시험 통과\n\n시작 시각은 ① 오전, ② 오후입니다. 원하는 번호를 말씀해 주시면 예약하겠습니다.";
    let items = classify_answer("ch-pd", &ProviderKind::Claude, prompt, async |body| {
        verdict(body, "목록", &["①", "②"])
    })
    .await;
    assert_eq!(items.unwrap(), ["①", "②"]);
}

#[tokio::test]
async fn marks_belong_to_the_offered_list() {
    for (text, expected) in [
        (
            "③ 빌드와 ④ 검증은 마쳤습니다. 배포 시간을 골라 주세요.\n1. 오전\n2. 오후",
            ["오전", "오후"],
        ),
        ("① 오전\n② 오후\n번호를 골라 주세요.", ["①", "②"]),
        (
            "① 조사\n② 문서 정리\n③ 시험 추가\n① 대신 ②와 ③ 중에서 하나를 골라 주세요.",
            ["②", "③"],
        ),
        (
            "1. 오전\n2. 오후\n1, 2번 중에서 골라 주세요.",
            ["오전", "오후"],
        ),
        (
            "1. 소리\n2. 진동\n완료 알림 방식을 골라 주세요.",
            ["소리", "진동"],
        ),
    ] {
        let got = classify_answer(
            "family-trip",
            &ProviderKind::Claude,
            text,
            async |_| unreachable!(),
        )
        .await;
        assert_eq!(got.unwrap_or_default(), expected, "{text}");
    }
    let excluded =
        "1. 조사\n2. 정리\n3. 시험\n어느 것을 할까요?\n1번과 2번은 제외하고 골라 주세요.";
    let got = classify_answer(
        "family-trip",
        &ProviderKind::Claude,
        excluded,
        async |_| unreachable!(),
    )
    .await;
    assert_eq!(got, None);
}

#[tokio::test]
async fn long_subset_keeps_original_numbers() {
    let detail = "사전 점검과 담당자 확인을 거쳐 진행합니다. ".repeat(5);
    let text =
        format!("1. 보류\n2. 목요일 {detail}\n3. 금요일 {detail}\n2번과 3번 중에서 골라 주세요.");
    let labels = answer_labels("family-trip", &text, async |_| unreachable!()).await;
    assert_eq!(labels, ["2", "3"]);
}

#[tokio::test]
async fn a_self_answer_does_not_hide_the_pending_choice() {
    let text =
        "시험은 통과했나요?\n네, 전부 통과했습니다.\n배포 시각을 골라 주세요.\n1. 오전\n2. 오후";
    let got = classify_answer("ch-pd", &ProviderKind::Claude, text, async |body| {
        verdict(body, "목록", &["오전", "오후"])
    })
    .await;
    assert_eq!(got.unwrap_or_default(), ["오전", "오후"]);
    let text = "시험은 통과했나요?\n네, 전부 통과했습니다.\n진행하라고 하시면 시작하겠습니다.";
    let got = attached_answer("ch-pd", &ProviderKind::Claude, text, async |_| {
        Ok(json!({"answer":"예아니오","probabilities":{"예아니오":0.9}}))
    })
    .await;
    let (_, question) = got.unwrap();
    assert_eq!(question, "진행하라고 하시면 시작하겠습니다.");
}

#[tokio::test]
async fn report_marks_are_not_times() {
    let report =
        "① 빌드, ② 시험, ③ 검증을 완료했습니다. 배포 시간을 골라 주세요.\n\n1. 오전\n2. 오후";
    let times = "점검 결과\n1. 빌드 성공\n2. 시험 통과\n시작 시각은 ① 오전, ② 오후입니다. 번호를 골라 주세요.";
    for (text, expected) in [(report, ["오전", "오후"]), (times, ["①", "②"])] {
        let got = classify_answer(
            "family-trip",
            &ProviderKind::Claude,
            text,
            async |_| unreachable!(),
        )
        .await;
        assert_eq!(got.unwrap_or_default(), expected, "{text}");
    }
}

#[tokio::test]
async fn exclusions_bound_the_offered_set() {
    let marked = "① 조사\n② 문서 정리\n③ 시험 추가\n① 제외하고 ②와 ③ 중에서 하나를 골라 주세요.";
    let done = "1. 조사 완료\n2. 문서 정리\n3. 시험 추가\n완료한 항목은 빼고 골라 주세요.";
    for (text, expected) in [(marked, ["②", "③"]), (done, ["문서 정리", "시험 추가"])] {
        let got = classify_answer(
            "family-trip",
            &ProviderKind::Claude,
            text,
            async |_| unreachable!(),
        )
        .await;
        assert_eq!(got.unwrap_or_default(), expected, "{text}");
    }
}

#[tokio::test]
async fn a_recommendation_does_not_cancel_the_options() {
    for end in [
        "추천은 2번인데 2번과 3번 중에서 골라 주세요.",
        "이번엔 2번 또는 3번으로 골라 주세요.",
    ] {
        let text = format!("1. 보류\n2. 목요일\n3. 금요일\n{end}");
        let got = classify_answer(
            "family-trip",
            &ProviderKind::Claude,
            &text,
            async |_| unreachable!(),
        )
        .await;
        assert_eq!(got.unwrap_or_default(), ["목요일", "금요일"], "{end}");
    }
}

#[tokio::test]
async fn instructions_after_a_question_are_not_the_request() {
    for note in [
        "참고로 1번 탭을 여시면 변경 이력을 볼 수 있습니다.",
        "다른 의견 있으시면 말씀해 주세요.",
    ] {
        let text = format!("배포 시각은 어느 쪽이 좋을까요?\n1. 오전\n2. 오후\n{note}");
        let list = classify_answer("ch-pd", &ProviderKind::Claude, &text, async |body| {
            verdict(body, "목록", &["오전", "오후"])
        })
        .await;
        assert_eq!(list.unwrap_or_default(), ["오전", "오후"], "{note}");
        let text = format!("지금 배포할까요?\n{note}");
        let got = attached_answer("ch-pd", &ProviderKind::Claude, &text, async |_| {
            Ok(json!({"answer":"예아니오","probabilities":{"예아니오":0.9}}))
        })
        .await;
        let (_, question) = got.unwrap();
        assert_eq!(question, "지금 배포할까요?", "{note}");
    }
    for (asked, note) in [
        (
            "원하는 시간을 알려 주세요.",
            "일정을 미리 공유해 줘서 고마워요.",
        ),
        (
            "원하는 시간을 골라 줘요.",
            "일정을 미리 공유해 줘서 고마워요.",
        ),
        (
            "첫 화면 시간을 골라 주세요.",
            "다른 의견 있으시면 말씀해 주세요.",
        ),
        (
            "첫 화면 시간을 골라 주세요.",
            "참고로 1번 탭을 여시면 변경 이력을 볼 수 있습니다.",
        ),
    ] {
        let text = format!("1. 오전\n2. 오후\n{asked}\n{note}");
        let got = attached_answer("ch-pd", &ProviderKind::Claude, &text, async |body| {
            verdict(body, "목록", &["오전", "오후"])
        });
        let (_, question) = got.await.unwrap();
        assert_eq!(question, asked, "{note}");
    }
    let yes_no = ["네", "아니요"];
    for (text, label) in [
        (
            "회의는 3시, 자료는 2시까지 준비해요. 그 시간이 곤란하시면 말씀해 주세요.",
            "없음",
        ),
        (
            "표지는 파란색으로 바꿨어요. 바꾸고 싶은 점이 있으면 말씀해 주세요. 없으면 이 모양으로 만들게요.",
            "없음",
        ),
        (
            "검사 둘이 끝났습니다. 팀장이 정할 것 하나: 마감 시각을 보일지입니다. 시각은 빼는 쪽을 추천합니다.",
            "예아니오",
        ),
        (
            "팀장이 정할 것: 세 조각으로 나누는 안을 추천해요. 답이 없으면 두 시에 첫 조각을 시작합니다.",
            "예아니오",
        ),
        (
            "남은 기준은 하나입니다. 기준 문장을 바꿔 닫자고 팀장에게 추천했습니다.",
            "예아니오",
        ),
        (
            "1. 접수를 고쳤습니다. 2. 화면을 고쳤습니다. 나머지는 팀장이 정합니다.",
            "예아니오",
        ),
        (
            "1. 접수를 고쳤습니다.\n2. 화면을 고쳤습니다.\n나머지는 팀장이 정합니다.",
            "예아니오",
        ),
        ("1. 접수 고치기\n2. 화면 고치기", "예아니오"),
        (
            "혹시 방금 태블릿에서 앱을 여셨나요? 계속 쓰실 거면 말씀해 주세요. 확인을 멈춰 두겠습니다.",
            "없음",
        ),
    ] {
        let got = classify_answer("ch-pd", &ProviderKind::Claude, text, async |body| {
            verdict(body, label, &[])
        });
        assert_eq!(got.await, None, "{text}");
    }
    for (text, label, offered, heading) in [
        (
            "카드와 글자가 어긋난 곳이 여섯 곳입니다. 여섯 곳을 고칠까요? 답이 없으면 그대로 둡니다.",
            "예아니오",
            yes_no,
            "여섯 곳을 고칠까요?",
        ),
        (
            "위 네 가지를 진행할까요? 1번부터 만드는 것을 추천합니다.",
            "예아니오",
            yes_no,
            "위 네 가지를 진행할까요? 1번부터 만드는 것을 추천합니다.",
        ),
        (
            "진행할지 정해 주시면 1번부터 하겠습니다. 답이 없으면 아무것도 바꾸지 않습니다.",
            "예아니오",
            yes_no,
            "진행할지 정해 주시면 1번부터 하겠습니다",
        ),
        (
            "둘 중 하나를 정해 주세요. 1. 지난 판정을 지우기(추천) 2. 새로 올리기",
            "목록",
            ["지난 판정을 지우기(추천)", "새로 올리기"],
            "둘 중 하나를 정해 주세요",
        ),
        (
            "첫 화면 색을 이대로 둘지 정해 주세요.",
            "예아니오",
            yes_no,
            "첫 화면 색을 이대로 둘지 정해 주세요.",
        ),
        (
            "**[설계 글](https://example.com/plan)** 의 `Vec<T>` 를 **배열**로 바꿀까요?",
            "예아니오",
            yes_no,
            "설계 글 의 Vec<T> 를 배열로 바꿀까요?",
        ),
        (
            "작은 화면과 태블릿과 큰 화면에서 모두 같은 크기로 보이도록 머리글과 본문의 간격을 지금보다 조금 더 넓힐까요?",
            "예아니오",
            yes_no,
            "작은 화면과 태블릿과 큰 화면에서 모두 같은 크기로 보이도록 머리글과 본문의 간격을 지금보다 조금 더 넓힐까요?",
        ),
        (
            "문제가 있으면 `가나 b` 확인해 주세요. 검색 주소는 `나 b` 확인해 주세요. 나머지는 이미 모두 마쳤습니다.",
            "예아니오",
            yes_no,
            "검색 주소는 나 b 확인해 주세요",
        ),
        (
            "저장할 곳을 골라 주세요. 1. 메모리: 빠름 2. **디스크: 오래 남음.** 메모리를 추천합니다.",
            "목록",
            ["메모리: 빠름", "디스크: 오래 남음."],
            "저장할 곳을 골라 주세요",
        ),
    ] {
        let got = attached_answer("ch-pd", &ProviderKind::Claude, text, async |body| {
            verdict(body, label, &offered)
        });
        let (answers, question) = got.await.unwrap_or_else(|| panic!("{text}"));
        assert_eq!(question, text);
        let shown = shown_lines(&answers, &question);
        assert_eq!(shown, [heading, offered[0], offered[1]], "{text}");
    }
}

#[tokio::test]
async fn thanks_after_time_choice_is_not_the_question() {
    let s = "1. 오전\n2. 오후\n원하는 시간을 알려 주세요.\n일정을 미리 공유해 줘서 고마워요.";
    let (_, q) = attached_answer("ch-pd", &ProviderKind::Claude, s, async |b| {
        verdict(b, "목록", &["오전", "오후"])
    })
    .await
    .unwrap();
    assert_eq!(q, "원하는 시간을 알려 주세요.");
}

#[tokio::test]
async fn approval_for_a_scheduled_action_keeps_yes_no() {
    let s = "세 시가 되면 배포해도 될지 알려 주세요.";
    let got = classify_answer("ch-pd", &ProviderKind::Claude, s, async |b| {
        verdict(b, "예아니오", &[])
    })
    .await;
    assert_eq!(got.unwrap_or_default(), ["네", "아니요"]);
}

#[tokio::test]
async fn query_string_is_part_of_the_heading() {
    let s = "검색 주소를 `/find?q=봄`으로 바꿀까요? 답이 없으면 기존 설정을 그대로 유지하겠습니다.";
    let (a, q) = attached_answer("ch-pd", &ProviderKind::Claude, s, async |b| {
        verdict(b, "예아니오", &[])
    })
    .await
    .unwrap();
    assert_eq!(q, s);
    assert_eq!(
        shown_lines(&a, &q)[0],
        "검색 주소를 /find?q=봄으로 바꿀까요?"
    );
}

#[tokio::test]
async fn inline_pick_does_not_send_the_recommendation() {
    let s = "시간을 골라 주세요. 1. 오전 2. 오후. 오전을 추천합니다.";
    let got = classify_answer("ch-pd", &ProviderKind::Claude, s, async |b| {
        let a = if b["options"][0][0] == "1" {
            "1"
        } else {
            "목록"
        };
        Ok(json!({"answer":a,"probabilities":{(a):0.9}}))
    })
    .await;
    assert_eq!(got.unwrap(), ["오전", "오후"]);
}

fn answer_scope(
    pool: &PgPool,
    provider: &str,
) -> crate::services::cluster::intake_router_hook::owner_record::output::Scope {
    crate::services::cluster::intake_router_hook::owner_record::output::Scope {
        pool: pool.clone(),
        provider: provider.to_owned(),
        execution: None,
    }
}

#[tokio::test]
async fn private_and_reserved_questions() {
    for agent in [
        "family-abc",
        "personal-desk",
        "ch-reviewer",
        "family-e2e",
        "chef-goat",
        "game-manager",
        "unknown",
    ] {
        for (text, allowed) in [
            ("이 순서가 맞나요?", true),
            (
                "제가 골라 봤어요.\n1. 바다 산책\n2. 시장 구경\n이 순서로 할까요?",
                true,
            ),
            ("파일을 지울 예정입니다. 이대로 할까요?", false),
            ("결제합니다. 이대로 할까요?", false),
            ("밖으로 보냅니다. 이대로 할까요?", false),
            ("외부 공개입니다. 이대로 할까요?", false),
        ] {
            let answer = classify_answer(agent, &ProviderKind::Claude, text, async |_| {
                panic!("private decision")
            })
            .await;
            assert_eq!(
                answer,
                allowed.then(|| vec!["네".to_owned(), "아니요".to_owned()]),
                "{agent} {text}"
            );
        }
    }
    let local = classify_answer(
        "family-trip",
        &ProviderKind::Claude,
        "1. 바다\n2. 산\n골라 주세요.",
        async |_| panic!("private decision"),
    )
    .await
    .unwrap();
    assert_eq!(local, ["바다", "산"]);
    assert!(
        classify_answer(
            "family-trip",
            &ProviderKind::Claude,
            "밖으로 보냅니다.\n1. 바다\n2. 산\n골라 주세요.",
            async |_| panic!("private decision")
        )
        .await
        .is_none()
    );
    assert!(auto::excluded("결정 포럼에 올렸습니다. 진행할까요?").is_some());
    let f = fixture_for(question()).await;
    let scope = answer_scope(&f.pool, "claude");
    let start =
        chrono::SubsecRound::trunc_subsecs(chrono::Utc::now(), 3) - chrono::Duration::minutes(1);
    let free = async |channel, parent, agent: &str, through| {
        auto::free(&scope, channel, parent, agent, start, through)
            .await
            .unwrap()
    };
    sqlx::query("INSERT INTO decision_requests(request_id,requester_agent_id,logical_channel_id,target_channel_id,
        request_ref,idempotency_key,payload_sha256,capability_sha256,title,context)
        VALUES($1,'relay','41','44','fixture','key','hash','cap','질문','설명')")
        .bind(uuid::Uuid::new_v4()).execute(&f.pool).await.unwrap();
    assert!(!free(44, 41, "relay", start).await);
    assert!(free(44, 40, "relay", start).await);
    assert!(free(44, 41, "other", start).await);
    let joined = start + chrono::Duration::seconds(10);
    auto::advance(&f.pool, 45, joined).await.unwrap();
    assert!(!free(45, 41, "relay", start).await);
    assert!(free(45, 41, "relay", joined).await);
    auto::advance(&f.pool, 45, joined + chrono::Duration::milliseconds(1))
        .await
        .unwrap();
    assert!(!free(45, 41, "relay", joined).await);
    sqlx::query(
        "INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation)
        VALUES('claude','46','local',8)",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let mut original = scope.clone();
    original.execution = Some(("local".into(), 8));
    let origin = original.execution_origin(46).unwrap();
    let mut restored = scope.clone();
    assert!(
        !auto::free(&restored, 46, 41, "relay", start, start)
            .await
            .unwrap()
    );
    assert!(!origin.restore_execution(&mut restored, 47));
    assert!(origin.restore_execution(&mut restored, 46));
    assert!(
        auto::free(&restored, 46, 41, "relay", start, start)
            .await
            .unwrap()
    );
    sqlx::query("UPDATE intake_session_owners SET generation=9 WHERE raw_channel_id='46'")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(
        !auto::free(&restored, 46, 41, "relay", start, start)
            .await
            .unwrap()
    );
    assert!(!free(42, 41, "relay", start).await);
    assert!(free(43, 41, "relay", start).await);
    assert!(free(42, 41, "another", start).await);
    crate::db::postgres::shared_config::insert_choice(
        &f.pool,
        "pending",
        r#"{"provider":"claude","channel":43,"state":"open"}"#,
    )
    .await
    .unwrap();
    assert!(!free(43, 41, "relay", start).await);
    assert!(
        accept(&f.pool, &f.click(0, 1), "claude", None, |_, _| false)
            .await
            .unwrap()
            .is_none()
    );
    f.finish().await;
}

async fn answer_fixture() -> Fixture {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (http, port, server, mock) = mock_http().await;
    let token = answer_token(8);
    let card = auto::snapshot(
        &["네", "아니요"].map(|s| (s.to_owned(), s.to_owned())),
        None,
        chrono::Utc::now() - chrono::Duration::minutes(1),
    );
    cards::publish(&pool, &token, (42, Some(41), 8), ("relay", "claude"), card)
        .await
        .unwrap();
    mock.lock().unwrap().originals.push(message());
    Fixture {
        db,
        pool,
        http: Arc::new(http),
        port,
        server,
        mock,
        token,
        cache: Default::default(),
    }
}

#[tokio::test]
async fn first_answer_wins() {
    for claimed in [false, true] {
        let f = answer_fixture().await;
        assert!(f.press(0, 0).await);
        let body: Value = sqlx::query_scalar("SELECT pending_payload FROM discord_chat_cards")
            .fetch_one(&f.pool)
            .await
            .unwrap();
        if claimed {
            assert!(cards::claim_pending(&f.pool, "local", &body).await);
        }
        auto::advance(&f.pool, 42, chrono::Utc::now())
            .await
            .unwrap();
        assert_eq!(
            cards::claim_pending(&f.pool, "local", &body).await,
            !claimed
        );
        cards::settle(
            &f.pool,
            body["origin_id"].as_str(),
            "unknown",
            "idle",
            false,
            Some(json!({})),
        )
        .await
        .unwrap();
        f.recover().await.unwrap();
        f.check("idle", 1, "closed").await;
        assert!(f.mock.lock().unwrap().inputs.is_empty());
        assert!(!f.press(1, 0).await);
        f.finish().await;
    }
    let f = answer_fixture().await;
    let mut other = f.click(0, 1);
    other.user.id = poise::serenity_prelude::UserId::new(10);
    let (first, second) = tokio::join!(
        f.press(0, 0),
        accept(&f.pool, &other, "claude", None, |_, _| true)
    );
    assert_ne!(first, second.unwrap().is_some());
    assert!(!f.press(0, 0).await);
    f.recover().await.unwrap();
    f.recover().await.unwrap();
    f.check("confirmed", 1, "closed").await;
    {
        let m = f.mock.lock().unwrap();
        assert_eq!(m.inputs.len(), 1);
        assert_eq!(m.inputs[0]["text"], if first { "네" } else { "아니요" });
        let last = m.edits.last().unwrap();
        assert_eq!(last["components"], json!([]));
        assert_eq!(
            last["content"],
            if first {
                "-# 보냄: 네"
            } else {
                "-# 보냄: 아니요"
            }
        );
    }
    f.finish().await;
    let f = answer_fixture().await;
    sqlx::query("UPDATE discord_chat_cards SET revision=1,displayed_revision=1")
        .execute(&f.pool)
        .await
        .unwrap();
    auto::advance(&f.pool, 42, chrono::Utc::now())
        .await
        .unwrap();
    assert!(!f.press(1, 0).await);
    f.recover().await.unwrap();
    f.check("idle", 2, "closed").await;
    assert!(f.mock.lock().unwrap().inputs.is_empty());
    f.finish().await;
    let f = answer_fixture().await;
    sqlx::query("UPDATE discord_chat_cards SET expires_at=now(), revision=1, displayed_revision=1")
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(!f.press(1, 1).await);
    cards::expire_answers(&f.pool, "claude").await.unwrap();
    f.recover().await.unwrap();
    f.check("idle", 2, "closed").await;
    assert_eq!(
        f.mock.lock().unwrap().edits.last().unwrap()["components"],
        json!([])
    );
    f.finish().await;
    let f = answer_fixture().await;
    assert!(f.press(0, 0).await);
    auto::advance(&f.pool, 42, chrono::Utc::now())
        .await
        .unwrap();
    f.recover().await.unwrap();
    f.check("confirmed", 1, "closed").await;
    assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
    assert!(!f.press(1, 1).await);
    f.finish().await;
    for code in [Code::FORBIDDEN, Code::NOT_FOUND] {
        let f = answer_fixture().await;
        assert!(f.press(0, 0).await);
        f.mock.lock().unwrap().original_failure = Some(code);
        super::super::local_api::with_scoped_for_tests(f.port, Some(f.pool.clone()), async {
            for _ in 0..2 {
                assert!(
                    resume(&f.pool, Some(&f.http), &f.token, &f.cache, |_| false)
                        .await
                        .unwrap()
                );
            }
        })
        .await;
        f.check("pending", 0, "active").await;
        {
            let mock = f.mock.lock().unwrap();
            assert_eq!(mock.original_reads, 1);
            assert!(mock.inputs.is_empty());
        }
        f.recover().await.unwrap();
        f.recover().await.unwrap();
        f.check("confirmed", 1, "closed").await;
        assert!(!f.press(1, 1).await);
        {
            let mock = f.mock.lock().unwrap();
            assert_eq!(mock.original_reads, 1);
            assert_eq!(mock.inputs.len(), 1);
            assert_eq!(mock.inputs[0]["text"], "네");
        }
        f.finish().await;
    }
}

async fn check_final_answer_logs(f: &Fixture) {
    let (writer, _guard) = capture_decisions();
    let scope = || answer_scope(&f.pool, "codex");
    let now = || chrono::Utc::now().timestamp_millis();
    auto::attach(scope(), &f.http, 42, now(), None)
        .await
        .unwrap();
    let logs = || {
        let output = String::from_utf8(std::mem::take(&mut *writer.0.lock().unwrap())).unwrap();
        output
            .lines()
            .map(str::trim)
            .filter(|s| s.contains("answer_button_decision"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert!(logs().is_empty());
    for (index, (text, result, reason)) in FINAL_ANSWERS.into_iter().enumerate() {
        let start = now();
        let id = (((start - 1420070400000) as u64) << 22) + 100 + index as u64;
        let mut original = message();
        original["id"] = json!(id.to_string());
        original["content"] = json!(text);
        f.mock.lock().unwrap().originals.push(original);
        let post = crate::services::tui_o::writer::PostedAnswer {
            id,
            text: text.into(),
            through_ms: None,
            origin: None,
            after_turn_id: None,
        };
        auto::attach(scope(), &f.http, 42, start, Some(post))
            .await
            .unwrap();
        assert_eq!(
            logs(),
            [format!(
                "answer_button_decision ai=codex channel_kind=other route=rules result={result} reason={reason}"
            )],
            "row {index}"
        );
    }
}

#[test]
fn answer_delivery_smoke() {
    use crate::services::chat::agy_delivery::{Transport, recovery_ports::RecordedPort};
    use crate::services::chat::outbound::answer_port::GatewayPort;
    use crate::services::tui_o::writer::DiscordPort;
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            for provider in ["claude","codex","antigravity"] {
                let mut config=crate::config::Config::default();
                config.agents=serde_yaml::from_str(&format!("[{{id: relay, name: Relay, provider: {provider}, channels: {{{provider}: '41'}}}}]")).unwrap();
                crate::config_live_reload::install(config);
                if provider == "codex" {
                    let probe = answer_fixture().await;
                    check_final_answer_logs(&probe).await;
                    probe.finish().await;
                }
                let mut f=answer_fixture().await;
                for index in 0..2 {
                    let start=chrono::Utc::now();
                    let id=(((start.timestamp_millis()-1420070400000) as u64)<<22)+index;
                    let mut original=message();
                    original["id"]=json!(id.to_string());
                    let question="[순서표](https://example.com/order)대로 **이 순서**가 맞나요?";
                    original["content"]=json!(question);
                    f.mock.lock().unwrap().originals.push(original);
                    let text=format!("{}\n{question}\n> 지난 문의는 해결됐나요?", "가".repeat(2100));
                    let port=GatewayPort::new(f.http.clone(),99).with_owner_scope(answer_scope(&f.pool,provider));
                    if index == 0 {
                        let mut pending=auto::snapshot(&[], None, start);
                        pending["createSurface"]["dataModel"]["observer"]=json!("prior-process");
                        assert!(cards::publish(&f.pool,&answer_token(id),(42,Some(41),id),("relay",provider),pending).await.unwrap());
                    }
                    let turn = (index == 0 || provider == "antigravity").then(|| crate::db::turns::discord_turn_id(42, 123+index));
                    let posted=Some(crate::services::tui_o::writer::PostedAnswer {id,text,through_ms:None,origin:None,after_turn_id:turn.clone()});
                    if index==0 || provider=="antigravity" {
                        RecordedPort::bind(port).recorded_answer(42,start.timestamp_millis(),posted);
                    } else {
                        port.answer_event(42,start.timestamp_millis(),posted);
                    }
                    f.token=answer_token(id);
                    await_within(async {
                        loop {
                            let ready:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM discord_chat_cards WHERE card_token=$1 AND displayed_revision=1)")
                                .bind(&f.token).fetch_one(&f.pool).await.unwrap();
                            if ready { break; }
                            tokio::task::yield_now().await;
                        }
                    },WAIT_CAP).await;
                    let card = crate::db::chat_cards::app::read(&f.pool, &[&f.token]).await.unwrap().pop().unwrap();
                    assert_eq!(card.after_turn_id, turn);
                    if index == 1 {
                        sqlx::query("UPDATE discord_chat_cards SET created_at=created_at-interval '2 days' WHERE card_token=$1")
                            .bind(&f.token).execute(&f.pool).await.unwrap();
                    }
                    let button = |label: &str, at: &str| {
                        json!({"type":2,"style":2,"label":label,"custom_id":format!("a2c:{}:1:{at}", f.token)})
                    };
                    {
                        let m = f.mock.lock().unwrap();
                        let live = m.edits.last().unwrap();
                        assert_eq!(
                            live["components"],
                            json!([{"type":1,"components":[button("네", "0"), button("아니요", "1")]}])
                        );
                        assert_eq!(
                            live["content"],
                            format!("{question}\n-# 순서표대로 이 순서가 맞나요?")
                        );
                    }
                    let mut click=f.click(1,0);
                    click.message.id=poise::serenity_prelude::MessageId::new(id);
                    assert!(accept(&f.pool,&click,provider,None,|parent,agent|parent==41 && agent=="relay").await.unwrap().is_some());
                    f.recover().await.unwrap();
                    let card = crate::db::chat_cards::app::read(&f.pool, &[&f.token]).await.unwrap().pop().unwrap();
                    let m=f.mock.lock().unwrap();
                    assert_eq!(m.inputs.len(),index as usize+1);
                    let sent = m.inputs.last().unwrap()["text"].as_str().unwrap();
                    if index == 0 {
                        assert_eq!(sent, format!("{question} → 네"));
                        assert_eq!(card.answer.as_deref(), Some(sent));
                    } else {
                        assert!(sent.ends_with(&format!("대한 답이에요.\n\n{question} → 네")), "{sent}");
                    }
                    let settled = m.edits.last().unwrap();
                    assert_eq!(settled["content"], format!("{question}\n-# 보냄: 네"));
                    assert_eq!(settled["components"], json!([]));
                }
                f.finish().await;
            }
        })
    });
}

async fn answer_card_fixture(content: &str, question: &str, choices: &[&str]) -> Fixture {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (http, port, server, mock) = mock_http().await;
    let token = answer_token(8);
    let mut original = message();
    original["content"] = json!(content);
    original["flags"] =
        json!(super::super::http::link_preview_flags(Some(ChannelId::new(42))).bits());
    mock.lock().unwrap().originals.push(original);
    let start = chrono::Utc::now() - chrono::Duration::minutes(1);
    let pending = auto::snapshot(&[], None, start);
    assert!(
        cards::publish(
            &pool,
            &token,
            (42, Some(41), 8),
            ("relay", "claude"),
            pending
        )
        .await
        .unwrap()
    );
    let items: Vec<_> = choices
        .iter()
        .map(|s| ((*s).to_owned(), (*s).to_owned()))
        .collect();
    let card = auto::snapshot(&items, Some(question), start);
    assert!(
        cards::show_answer(&pool, &token, card, content, None)
            .await
            .unwrap()
    );
    let f = Fixture {
        db,
        pool,
        http: Arc::new(http),
        port,
        server,
        mock,
        token,
        cache: Default::default(),
    };
    f.recover().await.unwrap();
    f
}

#[cfg(unix)]
#[test]
fn answer_button_click_keeps_body_and_shows_choice_in_place_pg() {
    use adk_runtime::services::session_host::surface_policy::{Relation, force_relation_for_test};

    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                use crate::services::chat::decisions::discussion::REFUSED;
                use crate::services::chat::terminal::relay_e2e::discord_mock;
                let mut config = crate::config::Config::default();
                config.agents = serde_yaml::from_str(
                    "[{id: relay, name: Relay, provider: claude, link_previews: true, channels: {claude: {id: '41'}}}]",
                )
                .unwrap();
                crate::config_live_reload::install(config);
                let _relation = force_relation_for_test(42, Relation::Child { parent: 41 });
                let question = "지금 바로 진행할까요?";
                let body = format!("작업 계획 https://example.test/article\n{question}\n-# ⏱️ 2초");
                let f =
                    answer_card_fixture(&body, question, &["지금 할게요", "나중에 할게요"]).await;
                let assert_previews = || {
                    let flags = f.mock.lock().unwrap().originals[0]["flags"].as_u64().unwrap();
                    assert_eq!(flags & super::super::http::NO_LINK_PREVIEWS.bits(), 0);
                };
                assert_previews();
                let shared =
                    crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                        Some(f.pool.clone()),
                    );
                shared.settings.write().await.owner_user_id = Some(9);
                let data = Data {
                    shared,
                    token: String::new(),
                    provider: ProviderKind::Claude,
                };
                let (_, url, gateway) =
                    discord_mock::start(discord_mock::DiscordMockState::new()).await;
                let ctx =
                    discord_mock::serenity_context(format!("http://127.0.0.1:{}", f.port), url)
                        .await;
                ctx.http.set_application_id(99.into());
                let _rest = crate::services::chat::state::test_rest::install(f.http.clone());
                let click = f.click(1, 0);
                let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
                f.mock.lock().unwrap().hold = Some((entered.clone(), release.clone()));
                super::super::local_api::with_scoped_for_tests(
                    f.port,
                    Some(f.pool.clone()),
                    async {
                        let watch = async {
                            await_within(entered.notified(), WAIT_CAP).await;
                            await_within(
                                async {
                                    loop {
                                        let sending = {
                                            let m = f.mock.lock().unwrap();
                                            m.originals[0]["components"] == json!([])
                                        };
                                        if sending {
                                            break;
                                        }
                                        tokio::task::yield_now().await;
                                    }
                                },
                                WAIT_CAP,
                            )
                            .await;
                            assert_eq!(
                                f.mock.lock().unwrap().originals[0]["content"],
                                format!("{body}\n-# 보내는 중: 지금 할게요")
                            );
                            assert_previews();
                            release.notify_one();
                        };
                        let (handled, ()) = tokio::join!(component(&ctx, &click, &data), watch);
                        assert!(handled.unwrap());
                        assert_previews();
                        {
                            let mut m = f.mock.lock().unwrap();
                            assert!(m.sent.is_empty());
                            assert!(m.private_texts().is_empty());
                            assert_eq!(m.originals[0]["components"], json!([]));
                            assert_eq!(
                                m.originals[0]["content"],
                                format!("{body}\n-# 보냄: 지금 할게요")
                            );
                            assert_eq!(m.inputs.len(), 1);
                            assert_eq!(m.inputs[0]["text"], format!("{question} → 지금 할게요"));
                        }
                        assert!(component(&ctx, &click, &data).await.unwrap());
                        {
                            let mut m = f.mock.lock().unwrap();
                            assert_eq!(m.private_texts(), [REFUSED]);
                            assert_eq!(m.inputs.len(), 1);
                        }
                    },
                )
                .await;
                gateway.abort();
                drop(data);
                f.finish().await;
            });
    });
}

#[tokio::test]
async fn answer_button_delivery_failure_restores_buttons_and_shows_reason_pg() {
    let question = "지금 배포할까요?";
    let body = format!("배포 준비가 끝났습니다.\n{question}");
    let f = answer_card_fixture(&body, question, &["네", "아니요"]).await;
    assert!(f.press(1, 0).await);
    f.mock.lock().unwrap().delivery = Some((
        Code::FORBIDDEN,
        json!({"ok": false, "error": "author_not_allowed"}),
    ));
    assert!(!f.deliver().await.unwrap());
    f.check("idle", 2, "active").await;
    {
        let m = f.mock.lock().unwrap();
        let orig = &m.originals[0];
        let rows = orig["components"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let buttons = rows[0]["components"].as_array().unwrap();
        assert_eq!(buttons.len(), 2);
        assert!(buttons.iter().all(|b| b.get("disabled").is_none()));
        assert_eq!(buttons[0]["custom_id"], format!("a2c:{}:2:0", f.token));
        assert_eq!(buttons[1]["custom_id"], format!("a2c:{}:2:1", f.token));
        assert_eq!(
            orig["content"],
            format!("{body}\n-# {question}\n-# 보내지 못함: 여기에 글을 보낼 권한이 없어요.")
        );
    }
    f.mock.lock().unwrap().delivery = None;
    assert!(f.press(2, 1).await);
    assert!(f.deliver().await.unwrap());
    f.check("confirmed", 3, "closed").await;
    {
        let m = f.mock.lock().unwrap();
        let orig = &m.originals[0];
        assert_eq!(orig["components"], json!([]));
        assert_eq!(orig["content"], format!("{body}\n-# 보냄: 아니요"));
        assert_eq!(m.inputs.len(), 2);
        assert_eq!(m.inputs[1]["text"], format!("{question} → 아니요"));
    }
    f.finish().await;
}

#[tokio::test]
async fn answer_button_question_subtext_full_length_and_2000_boundary_pg() {
    let long_question = "작은 화면과 태블릿과 큰 화면에서 모두 같은 크기로 보이도록 머리글과 본문의 간격을 지금보다 조금 더 넓힐까요?";
    assert!(long_question.chars().count() > 40);
    let no_previews = super::super::http::NO_LINK_PREVIEWS.bits();

    let body = format!("검토 결과를 정리했습니다.\n{long_question}");
    let f = answer_card_fixture(&body, long_question, &["네", "아니요"]).await;
    {
        let m = f.mock.lock().unwrap();
        let orig = &m.originals[0];
        let rows = orig["components"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(
            rows.iter()
                .flat_map(|r| r["components"].as_array().unwrap())
                .all(|b| b.get("disabled") != Some(&json!(true)))
        );
        assert_eq!(orig["content"], format!("{body}\n-# {long_question}"));
        assert_eq!(orig["embeds"], json!([]));
    }
    auto::advance(&f.pool, 42, chrono::Utc::now())
        .await
        .unwrap();
    f.recover().await.unwrap();
    {
        let m = f.mock.lock().unwrap();
        assert_eq!(m.originals[0]["components"], json!([]));
        assert_eq!(m.originals[0]["content"], body);
    }
    f.finish().await;

    let near_full = format!("{}\n{long_question}", "가".repeat(1932));
    assert_eq!(near_full.encode_utf16().count(), 1995);
    let f = answer_card_fixture(&near_full, long_question, &["네", "아니요"]).await;
    {
        let m = f.mock.lock().unwrap();
        let orig = &m.originals[0];
        assert_eq!(orig["content"], near_full);
        assert_eq!(
            orig["embeds"],
            json!([{"description": format!("-# {long_question}")}])
        );
        assert_eq!(orig["flags"].as_u64().unwrap() & no_previews, 0);
        let rows = orig["components"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0]["components"]
                .as_array()
                .unwrap()
                .iter()
                .all(|b| b.get("disabled") != Some(&json!(true)))
        );
    }
    assert!(f.press(1, 0).await);
    assert!(f.deliver().await.unwrap());
    {
        let m = f.mock.lock().unwrap();
        let orig = &m.originals[0];
        assert_eq!(orig["content"], near_full);
        assert_eq!(orig["embeds"], json!([{"description": "-# 보냄: 네"}]));
        assert_eq!(orig["flags"].as_u64().unwrap() & no_previews, 0);
        assert_eq!(orig["components"], json!([]));
    }
    f.finish().await;

    let transitional = format!("{}\n{long_question}", "가".repeat(1922));
    assert_eq!(transitional.encode_utf16().count(), 1985);
    let f = answer_card_fixture(&transitional, long_question, &["네", "아니요"]).await;
    {
        let m = f.mock.lock().unwrap();
        let orig = &m.originals[0];
        assert_eq!(orig["content"], transitional);
        assert_eq!(
            orig["embeds"],
            json!([{"description": format!("-# {long_question}")}])
        );
    }
    assert!(f.press(1, 0).await);
    assert!(f.deliver().await.unwrap());
    {
        let m = f.mock.lock().unwrap();
        let orig = &m.originals[0];
        assert_eq!(orig["content"], format!("{transitional}\n-# 보냄: 네"));
        assert_eq!(orig["embeds"], json!([]));
        assert_ne!(orig["flags"].as_u64().unwrap() & no_previews, 0);
        assert_eq!(orig["components"], json!([]));
    }
    f.finish().await;
}
