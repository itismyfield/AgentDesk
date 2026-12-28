use super::*;
#[cfg(test)]
use crate::db::test_postgres_db::TestPostgresDb;
#[cfg(test)]
use crate::services::discord::DiscordBotSettings;
use crate::services::discord::a2ui::OPENUI;
#[cfg(unix)]
use crate::services::session_host::registry::session_core_rig_tests::CoreSession;
use crate::test_support::wait::{WAIT_CAP, await_within};

fn sample() -> Surface {
    Surface::publication(&json!({"version":"1.0","createSurface":{
        "surfaceId":"report","catalogId":OPENUI,"oneShot":false,"dataModel":{"selected":[]},
        "components":[
            {"id":"root","component":"Card","accent_color":123,"children":["h","f","ctx","inner","table","a","b","s"]},
            {"id":"h","component":"Header","text":"Title","separator":true},
            {"id":"f","component":"Fields","fields":[{"label":"Key","value":"Value"}]},
            {"id":"ctx","component":"Context","text":"details"},
            {"id":"inner","component":"Card","title":"Summary","children":["l"]},
            {"id":"l","component":"List","items":["first",{"text":"second","action":"item"}]},
            {"id":"table","component":"Table","headers":["ID","name"],"rows":[["one","A"]]},
            {"id":"a","component":"Button","child":"la","action":{"event":{"name":"a"}}},
            {"id":"b","component":"Button","child":"lb","action":{"event":{"name":"b"}}},
            {"id":"item","component":"Button","child":"li","oneShot":true,"action":{"event":{"name":"item"}}},
            {"id":"la","component":"Text","text":"A"},{"id":"lb","component":"Text","text":"B"},{"id":"li","component":"Text","text":"Choose"},
            {"id":"s","component":"Select","submitOnSelect":true,"options":[{"label":"Yes","value":"Y"}],"value":{"@path":"/selected"}}
        ]}})).unwrap()
}

use axum::{
    Json,
    http::{Method, Uri},
};
use std::sync::Mutex;
use tokio::sync::Notify;

#[derive(Default)]
struct Mock {
    #[cfg(test)]
    sent: Vec<Value>,
    #[cfg(test)]
    sent_paths: Vec<String>,
    #[cfg(test)]
    multipart: Vec<u8>,
    #[cfg(test)]
    callbacks: Vec<Value>,
    #[cfg(test)]
    inputs: Vec<Value>,
    #[cfg(test)]
    edits: Vec<Value>,
    #[cfg(test)]
    delivery: Option<(Code, Value)>,
    patch: Option<Code>,
    hold: Option<(Arc<Notify>, Arc<Notify>)>,
}

#[cfg(test)]
struct Fixture {
    db: TestPostgresDb,
    pool: PgPool,
    http: Http,
    token: String,
    port: u16,
    server: tokio::task::JoinHandle<()>,
    mock: Arc<Mutex<Mock>>,
}

fn message() -> Value {
    json!({"id":"8","channel_id":"42","author":{"id":"99","username":"u","discriminator":"0"},
                "content":"","timestamp":"2026-07-26T00:00:00.000000+00:00","edited_timestamp":null,
                "tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],
                "embeds":[],"pinned":false,"type":0})
}
#[cfg(test)]
async fn fixture() -> Fixture {
    fixture_for(sample().snapshot()).await
}

#[cfg(test)]
async fn fixture_for(card: Value) -> Fixture {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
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
                if method == Method::GET {
                    return match uri.path() {
                        "/api/v10/channels/860302" => (Code::OK, Json(json!({"id":"860302","type":11,"name":"known","guild_id":"12","parent_id":"860301"}))),
                        "/api/v10/channels/860303" => (Code::OK, Json(json!({"id":"860303","type":11,"name":"unknown","guild_id":"12"}))),
                        _ => (Code::NOT_FOUND, Json(json!({"message":"Unknown Channel","code":10003}))),
                    };
                }
                if headers
                    .get("content-type")
                    .is_some_and(|v| v.as_bytes().starts_with(b"multipart/form-data"))
                {
                    assert_eq!(method, Method::POST);
                    assert_eq!(uri.path(), "/api/v10/channels/42/messages");
                    events.lock().unwrap().multipart = bytes.to_vec();
                    return (Code::OK, Json(message()));
                }
                let body: Value = serde_json::from_slice(&bytes).unwrap();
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
                    (Method::PATCH, "/api/v10/webhooks/99/t/messages/@original") => {}
                    (Method::POST, "/api/agents/relay/turn/deliver") => {
                        m.inputs.push(body);
                        let (code, result) = m
                            .delivery
                            .clone()
                            .unwrap_or((Code::OK, json!({"delivery":"started"})));
                        return (code, Json(result));
                    }
                    (Method::POST, path @ ("/api/v10/channels/42/messages" | "/api/v10/channels/860301/messages" | "/api/v10/channels/860302/messages")) => {
                        m.sent.push(body);
                        m.sent_paths.push(path.to_owned());
                    }
                    (Method::PATCH, "/api/v10/channels/42/messages/8") => {
                        m.edits.push(body);
                        status = m.patch.unwrap_or(Code::OK);
                    }
                    _ => panic!("unexpected request {uri}"),
                }
                if !status.is_success() {
                    return (status, Json(json!({"message":"edit failed","code":10008})));
                }
                (status, Json(message()))
            }
        },
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let channels = (ChannelId::new(42), ChannelId::new(41));
    let binding = ("relay", "claude");
    let receipt = publish(&pool, &http, channels, binding, &card)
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
        http,
        token,
        port: addr.port(),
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
                use crate::services::discord::{health::HealthRegistry, make_shared_data_for_tests_with_storage, shared_state::test_rest};

                let mut config = crate::config::Config::default();
                config.agents = serde_yaml::from_str("[{id: relay, name: Relay, provider: claude, channels: {claude: '860301'}}]").unwrap();
                crate::config_live_reload::install(config);
                let f = fixture().await;
                let http = Arc::new(poise::serenity_prelude::HttpBuilder::new("card-fixture")
                    .proxy(format!("http://127.0.0.1:{}", f.port))
                    .ratelimiter_disabled(true)
                    .build());
                let _rest = test_rest::install(http);
                let registry = HealthRegistry::new();
                let shared = make_shared_data_for_tests_with_storage(Some(f.pool.clone()));
                shared.settings.write().await.allowed_channel_ids = vec![860301];
                registry.register("claude".into(), shared).await;
                let card = json!({"version":"1.0","createSurface":{"surfaceId":"report","catalogId":OPENUI,"components":[{"id":"root","component":"Header","text":"Summary"}]}});
                for id in [860301, 860302] {
                    let receipt = post(&registry, &f.pool, ChannelId::new(id), &card).await.unwrap();
                    assert_eq!(receipt["ok"], true, "{id}");
                }
                for id in [860303, 860304] {
                    assert!(matches!(post(&registry, &f.pool, ChannelId::new(id), &card).await, Err(PostError::Status(Code::FORBIDDEN))), "{id}");
                }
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

#[cfg(unix)]
pub async fn pressed(pool: &PgPool, provider: &str, channel: u64, parent: u64) -> Value {
    let token = uuid::Uuid::new_v4().simple().to_string();
    sqlx::query("INSERT INTO discord_chat_cards(card_token,agent_id,channel_id,provider,card_message_id,snapshot,expires_at,parent_channel_id)
        VALUES($1,'agent',$2,$3,8,$4,now()+interval '1 hour',$5)")
        .bind(&token).bind(channel as i64).bind(provider).bind(sample().snapshot()).bind((parent!=channel).then_some(parent as i64)).execute(pool).await.unwrap();
    let mut button = click(&token, 0, 0);
    button.channel_id = poise::serenity_prelude::ChannelId::new(channel);
    button.user.id = 200.into();
    assert!(
        accept(pool, &button, provider, |_, _| true)
            .await
            .unwrap()
            .is_some()
    );
    sqlx::query_scalar("SELECT pending_payload FROM discord_chat_cards WHERE card_token=$1")
        .bind(token)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn click(token: &str, revision: i64, index: usize) -> ComponentInteraction {
    serde_json::from_value(json!({
        "id":"9001","application_id":"99","type":3,
        "data":{"custom_id":format!("a2c:{token}:{revision}:{index}"),"component_type":2},
        "channel_id":"42","user":{"id":"9","username":"owner","discriminator":null},
        "token":"t","version":1,"locale":"ko","entitlements":[],
        "authorizing_integration_owners":{},"attachment_size_limit":1,"message":message()
    }))
    .unwrap()
}
#[cfg(test)]
impl Fixture {
    fn click(&self, revision: i64, index: usize) -> ComponentInteraction {
        click(&self.token, revision, index)
    }
    async fn press(&self, rev: i64, index: usize) -> bool {
        accept(
            &self.pool,
            &self.click(rev, index),
            "claude",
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
        super::super::internal_api::with_scoped_for_tests(
            self.port,
            Some(self.pool.clone()),
            resume(&self.pool, &self.http, &self.token),
        )
        .await
    }
    async fn pick(&self, revision: i64, index: usize, values: &[&str]) {
        let mut select = self.click(revision, index);
        select.data.kind = Kind::StringSelect {
            values: values.iter().map(|v| v.to_string()).collect(),
        };
        let accepted = accept(&self.pool, &select, "claude", |_, _| true).await;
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
            "SELECT delivery_state,displayed_revision,status FROM discord_chat_cards",
        )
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

#[tokio::test]
async fn a2ui_openui_card_post_and_single_delivery() {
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
    let mut envelope = sample().snapshot();
    envelope["createSurface"]["components"][1]["text"] = json!("한".repeat(4001));
    let receipt = publish(
        &f.pool,
        &f.http,
        (42.into(), 41.into()),
        ("relay", "claude"),
        &envelope,
    )
    .await
    .unwrap();
    assert_eq!(receipt["fallback"], true);
    assert!(receipt["message_ids"].as_array().unwrap().len() >= 3);
    for msg in &f.mock.lock().unwrap().sent[1..] {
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
        1
    );
    let owned_elsewhere = DiscordBotSettings {
        owner_user_id: Some(2),
        ..Default::default()
    };
    let c = f.click(0, 1);
    assert!(
        accept(&f.pool, &c, "claude", |_, _| owned_elsewhere
            .allows_human_input(9))
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        accept(&f.pool, &c, "claude", |_, _| false)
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
        assert_eq!(line, "전달을 확인하지 못함 · A");
        assert_eq!(parts[9]["components"][0]["disabled"], true);
        f.finish().await;
    }
}

#[cfg(test)]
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
    for admitted in [false, true] {
        let f = fixture_for(question()).await;
        assert!(f.press(0, 1).await);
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
            assert_eq!(line, "전달을 확인하지 못함 · 보내기");
            assert!(!f.press(1, 1).await);
        } else {
            assert!(!outcome.unwrap());
            f.check("idle", 1, "active").await;
            assert!(button.get("disabled").is_none());
            assert_eq!(button["label"], "보내기");
            assert_eq!(line, "보내지 못함: 입력 권한이 없습니다");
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
    for code in [Code::OK, Code::FORBIDDEN, Code::NOT_FOUND] {
        let f = fixture().await;
        assert!(f.press(0, 1).await);
        f.mock.lock().unwrap().patch = Some(Code::INTERNAL_SERVER_ERROR);
        f.recover().await.unwrap();
        f.check("confirmed", 0, "active").await;
        f.mock.lock().unwrap().patch = Some(code);
        f.recover().await.unwrap();
        let edits = f.mock.lock().unwrap().edits.len();
        f.recover().await.unwrap();
        if code == Code::OK {
            f.check("confirmed", 1, "active").await;
        } else {
            f.check("confirmed", 0, "closed").await;
        }
        assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
        assert_eq!(f.mock.lock().unwrap().edits.len(), edits);
        f.finish().await;
    }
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
        )
        .await
        .unwrap_err();
        assert!(matches!(error, PostError::Invalid(reason) if reason.to_string() == detail));
    }
    assert_eq!(f.mock.lock().unwrap().sent.len(), 1);
    f.finish().await;
}

#[cfg(unix)]
#[test]
fn a2ui_modal_submit_routes_through_intake_gate() {
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(modal_roundtrip(false));
    });
}

#[cfg(unix)]
#[test]
fn a2ui_modal_select_is_picked_on_card_and_submitted_with_form() {
    crate::config::snapshot_reader_support::isolated(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(modal_roundtrip(true));
    });
}

#[cfg(unix)]
#[cfg(test)]
async fn modal_roundtrip(select: bool) {
    use crate::services::discord::{
        make_shared_data_for_tests_with_storage, router, tui_prompt_relay::relay_e2e::discord_mock,
    };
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
    let mut body = f.mock.lock().unwrap().sent[0].clone();
    if select {
        let rows = &body["components"][0]["components"];
        assert_eq!(rows[0]["components"][0]["type"], 3);
        assert_eq!(rows[1]["components"][0]["disabled"], true);
        let mut pick = f.click(0, 0);
        pick.data.kind = Kind::StringSelect {
            values: vec!["late".into()],
        };
        let accepted = accept(&f.pool, &pick, "claude", |_, _| true).await.unwrap();
        assert!(accepted.is_some());
        f.recover().await.unwrap();
        let mock = f.mock.lock().unwrap();
        assert!(mock.inputs.is_empty());
        body = mock.edits[0].clone();
    }
    let opener = &body["components"][0]["components"][index]["components"][0];
    assert_eq!(opener["custom_id"], button_id);
    assert!(opener.get("disabled").is_none());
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
    let mut button = f.click(0, 0);
    button.guild_id = Some(12.into());
    button.data.custom_id = button_id;
    let event = FullEvent::InteractionCreate {
        interaction: Interaction::Component(button),
    };
    Box::pin(router::handle_event(&ctx, &event, &data))
        .await
        .unwrap();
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
    super::super::internal_api::with_scoped_for_tests(f.port, Some(f.pool.clone()), async {
        Box::pin(router::handle_event(
            &ctx,
            &submission(10, 9002, "1"),
            &data,
        ))
        .await
        .unwrap();
        assert!(f.mock.lock().unwrap().inputs.is_empty());
        for (id, bad) in [(9005, "1,2"), (9006, "")] {
            Box::pin(router::handle_event(&ctx, &submission(9, id, bad), &data))
                .await
                .unwrap();
            assert!(f.mock.lock().unwrap().inputs.is_empty());
        }
        let (a, b) = (
            submission(9, 9003, "-1,245.25"),
            submission(9, 9004, "-1,245.25"),
        );
        tokio::try_join!(
            Box::pin(router::handle_event(&ctx, &a, &data)),
            Box::pin(router::handle_event(&ctx, &b, &data))
        )
        .unwrap();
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
    }
    gateway.abort();
    drop(data);
    f.finish().await;
}

#[cfg(unix)]
pub struct Desk<'a> {
    pub rig: super::super::turn_presence::activity::unbound::live::fixture_tests::Rig,
    pub core: &'a crate::services::session_host::registry::session_core_rig_tests::FakeCore,
    pub nonce: String,
    #[cfg(test)]
    http: Arc<Http>,
    sent: Sent,
    #[cfg(test)]
    discord: Arc<Mutex<Mock>>,
    #[cfg(test)]
    keyed: Arc<Notify>,
    serving: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
#[cfg(test)]
fn on_desk(
    kind: crate::services::session_host::HostKind,
    (id, parent): (u64, Option<u64>),
    check: impl AsyncFnOnce(&mut Desk<'_>),
) {
    with_desk(kind, (id, parent), false, check)
}

#[cfg(unix)]
pub fn with_desk(
    kind: crate::services::session_host::HostKind,
    (id, parent): (u64, Option<u64>),
    pending: bool,
    check: impl AsyncFnOnce(&mut Desk<'_>),
) {
    provider_desk(ProviderKind::Claude, kind, (id, parent), pending, check)
}

#[cfg(unix)]
fn provider_desk(
    provider: ProviderKind,
    kind: crate::services::session_host::HostKind,
    (id, parent): (u64, Option<u64>),
    pending: bool,
    check: impl AsyncFnOnce(&mut Desk<'_>),
) {
    use super::super::turn_presence::activity::unbound::live::fixture_tests::Rig;
    use crate::config::session_hosts::force_config_for_test;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedOwner, HostedState, test_support::record,
    };
    use crate::services::session_host::registry::session_core_rig_tests::{FakeCore, boot_config};
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::tui_prompt_dedupe::{binding_context, binding_events, hosted_listing};
    use std::mem::forget;

    let core = FakeCore::start(kind);
    let bound = parent.unwrap_or(id).to_string();
    let config = boot_config(("test-node", &bound, &provider), kind, &[&core]);
    let install = move || {
        let relation = parent.map(|parent| Relation::Child { parent });
        let relation = relation.map(|relation| force_relation_for_test(id, relation));
        (force_config_for_test(&config), relation)
    };
    let install = Arc::new(install);
    let on_worker = install.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(move || {
            binding_events::set_test_root(crate::config::runtime_root().as_deref());
            forget(on_worker());
        })
        .build()
        .unwrap();
    runtime.block_on(async {
        let make = super::super::make_shared_data_for_tests_with_storage;
        let mut rig = Rig::new_on(make, id, true, false).await;
        Arc::get_mut(&mut rig.shared)
            .unwrap()
            .set_token_hash_for_test(&format!("desk-{id}"));
        Arc::get_mut(&mut rig.shared).unwrap().provider = provider.clone();
        rig.shared.settings.write().await.provider = provider.clone();
        let agent = &mut rig.config.agents[0];
        agent.provider = provider.as_str().to_owned();
        let mut channel = agent.channels.get("claude").unwrap().clone();
        channel.id = Some(bound.clone());
        agent.channels = crate::config::AgentChannels::new().with(provider.as_str(), channel);
        let path = crate::runtime_layout::config_file_path(rig.root.path());
        std::fs::write(path, serde_yaml::to_string(&rig.config).unwrap()).unwrap();
        crate::config_live_reload::install(rig.config.clone());
        if let Some(parent) = parent {
            use super::super::session_runtime::remember_thread_parent_for_tests;
            remember_thread_parent_for_tests(id.into(), parent.into());
        }
        let path = rig.root.path().join("parent.jsonl");
        let first = if provider == ProviderKind::Codex {
            json!({"type":"session_meta","payload":{"id":"parent","source":"cli","originator":"codex-tui","cwd":rig.root.path()}})
        } else { json!({"type":"user","uuid":"a","message":{"content":"turn"}}) };
        std::fs::write(&path,format!("{first}\n")).unwrap();
        let name = provider.build_tmux_session_name(&format!("s1e-{id}"));
        let _turn = if pending { None } else { Some(rig.bind_transcript(&provider, &path).await) };
        let nonce = if pending {
            use crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_hashed;
            let hash = &rig.shared.token_hash;
            let key = super::super::adk_session::build_namespaced_session_key(hash, &provider, &name);
            seed_session_row_hashed(rig.pool(), &key, id, hash, None).await;
            uuid::Uuid::new_v4().simple().to_string()
        } else {
            hosted_listing(&name).unwrap().0
        };
        let context = serde_json::from_value(json!({
            "schema":1,"provider":provider.as_str(),"created_at":chrono::Utc::now(),
            "execution_nonce":nonce,"tmux_session":name,"channel_id":id,
            "owner_runtime_root":"fixture","host":"desk","expected_native_session_id":"parent",
            "launch_mode":"fresh","provider_root":null
        }));
        binding_context::PreparedIncarnation::create(context.unwrap()).unwrap();
        let owner = HostedOwner {
            provider: provider.as_str().into(),
            discord_token_hash: rig.shared.token_hash.clone(),
            channel_id: id.to_string(),
            logical_key: name,
            owner_node: "test-node".into(),
            runtime_root: rig.root.path().display().to_string(),
        };
        let mut execution = record(&owner, &nonce, HostedState::Bound);
        execution.expected.as_mut().unwrap().binding_provider=owner.provider.clone();
        if pending { execution.state = HostedState::Pending; }
        drop(core.take_over_stored(rig.pool(), &mut execution, &[]).await);
        let _hosts = install();
        let keyed = Arc::new(Notify::new());
        let pressed = keyed.clone();
        core.world().on_key = Some(Box::new(move |session, key| {
            match key {
                "esc" | "escape" => session.report("idle"),
                _ => session.report("working"),
            }
            pressed.notify_one();
        }));
        let discord = Arc::new(Mutex::new(Mock::default()));
        let (sent, http, server) = desk_discord(id, discord.clone()).await;
        let _rest = super::super::shared_state::test_rest::install(http.clone());
        let mut desk = Desk {
            serving: tokio::spawn(super::super::session_choice::follow(
                Arc::downgrade(&rig.shared),
                provider,
            )),
            rig,
            core: &core,
            nonce,
            #[cfg(test)]
            http,
            sent,
            #[cfg(test)]
            discord,
            #[cfg(test)]
            keyed,
        };
        check(&mut desk).await;
        desk.stop().await;
        server.abort();
        desk.rig.close().await;
    });
}

#[cfg(unix)]
type Sent = tokio::sync::watch::Sender<Vec<(Method, u64, Value)>>;

#[cfg(unix)]
async fn desk_discord(
    channel: u64,
    discord: Arc<Mutex<Mock>>,
) -> (Sent, Arc<Http>, tokio::task::JoinHandle<()>) {
    let sent = Sent::default();
    let log = sent.clone();
    let app =
        axum::Router::new().fallback(move |method: Method, uri: Uri, bytes: axum::body::Bytes| {
            let log = log.clone();
            let discord = discord.clone();
            async move {
                if method == Method::PATCH
                    && let Some(code) = discord.lock().unwrap().patch.take()
                {
                    let error = if code == Code::NOT_FOUND {
                        10003
                    } else {
                        50013
                    };
                    return (code, Json(json!({"message":"edit failed","code":error})));
                }
                let hold = discord
                    .lock()
                    .unwrap()
                    .hold
                    .take_if(|_| method == Method::POST);
                let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
                let mut reply = message();
                log.send_modify(|log| {
                    let posts = log.iter().filter(|(how, ..)| *how == Method::POST).count();
                    let last = uri.path().rsplit('/').next().unwrap_or_default();
                    let id = last.parse().unwrap_or(posts as u64 + 1);
                    reply["id"] = json!(id.to_string());
                    reply["channel_id"] = json!(channel.to_string());
                    log.push((method, id, body));
                });
                if let Some((entered, release)) = hold {
                    entered.notify_one();
                    await_within(release.notified(), WAIT_CAP).await;
                }
                (Code::OK, Json(reply))
            }
        });
    let app = app.route(
        &format!("/api/v10/channels/{channel}/typing"),
        axum::routing::post(|| async { Code::NO_CONTENT }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = poise::serenity_prelude::HttpBuilder::new("desk")
        .proxy(format!("http://{}", listener.local_addr().unwrap()))
        .ratelimiter_disabled(true)
        .build();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (sent, Arc::new(http), server)
}

#[cfg(unix)]
#[cfg(test)]
fn buttons(card: &Value) -> Vec<(String, String, bool)> {
    match card {
        Value::Array(items) => items.iter().flat_map(buttons).collect(),
        Value::Object(fields) if fields.get("type") == Some(&json!(2)) => {
            let text = |name: &str| card[name].as_str().unwrap_or_default().to_owned();
            vec![(text("label"), text("custom_id"), card["disabled"] == true)]
        }
        Value::Object(fields) => fields.values().flat_map(buttons).collect(),
        _ => Vec::new(),
    }
}

#[cfg(unix)]
impl Desk<'_> {
    async fn hook(&self, kind: &str, tool: &str, id: Option<&str>, more: Value) {
        use crate::services::claude_tui::hook_server::{
            HookServerState, hook_receiver_router_with_state, relay_receipts,
        };
        use crate::services::tui_prompt_dedupe::binding_context::{
            BINDING_HEADER, CapturedContext, HookBindingEnvelope, execution_context,
        };
        use tower::ServiceExt;
        let mut payload = json!({"prompt_id":"turn","tool_name":tool,"tool_use_id":id});
        let fields = payload.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        let context = execution_context("claude", &self.nonce).unwrap();
        let envelope = HookBindingEnvelope {
            context: CapturedContext::Captured(context.into()),
            observed: Default::default(),
        };
        let now = chrono::Utc::now();
        let request = axum::http::Request::post(format!("/hooks/claude/{kind}?session_id=parent"))
            .header("content-type", "application/json")
            .header(BINDING_HEADER, envelope.encode().unwrap())
            .header(
                relay_receipts::RELAY_REQUEST_ID_HEADER,
                uuid::Uuid::new_v4().to_string(),
            )
            .header(relay_receipts::RELAY_PUBLISHED_AT_HEADER, now.to_rfc3339())
            .header(
                relay_receipts::RELAY_DEADLINE_HEADER,
                (now + chrono::Duration::minutes(1)).to_rfc3339(),
            )
            .body(axum::body::Body::from(payload.to_string()))
            .unwrap();
        let router = hook_receiver_router_with_state(HookServerState::new());
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), Code::ACCEPTED);
    }

    #[cfg(test)]
    async fn bash(&self, id: &str, command: &str) {
        let input = json!({"tool_input":{"command":command}});
        self.hook("PreToolUse", "Bash", Some(id), input).await;
        let asked = json!({"tool_input":{"command":command},"permission_suggestions":[
            {"type":"addRules","behavior":"allow","destination":"localSettings"}]});
        self.hook("PermissionRequest", "Bash", None, asked).await;
    }

    pub async fn tick(&self) {
        let shared = &self.rig.shared;
        let _ = super::super::turn_presence::activity::Reading::supervised_for_tests(
            shared,
            self.rig.channel,
        )
        .await
        .publish_if_current(|| ())
        .await;
    }

    pub async fn ask(&self, kind: &'static str, msg: &str) {
        self.core.world().sessions[0].ask(kind, msg);
        self.tick().await;
    }

    pub async fn card(&self, method: Method, id: u64, says: &str) -> Value {
        let mut seen = self.sent.subscribe();
        let found = |(how, at, body): &&(Method, u64, Value)| {
            *how == method && *at == id && body.to_string().contains(says)
        };
        let log = seen.wait_for(|log| log.iter().any(|sent| found(&sent)));
        let log = await_within(log, WAIT_CAP).await.unwrap();
        log.iter().find(found).unwrap().2.clone()
    }

    pub async fn answerable(&self, id: u64) {
        let stored = async {
            loop {
                let row = sqlx::query_scalar::<_, String>(
                    "SELECT value FROM kv_meta WHERE key LIKE 'session_choice:%'",
                );
                let row = row.fetch_optional(self.rig.pool()).await.unwrap();
                let card: Value =
                    serde_json::from_str(&row.unwrap_or_default()).unwrap_or_default();
                if card["message"] == id
                    && card["state"] == "open"
                    && card["shown"] == card["revision"]
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        };
        await_within(stored, WAIT_CAP).await;
    }

    #[cfg(test)]
    async fn shown(&self, id: u64) -> Value {
        self.answerable(id).await;
        self.sent
            .borrow()
            .iter()
            .rev()
            .find(|(_, at, _)| *at == id)
            .unwrap()
            .2
            .clone()
    }

    #[cfg(test)]
    async fn disabled(&self, id: u64) -> Value {
        let mut seen = self.sent.subscribe();
        let closed = |(how, at, body): &&(Method, u64, Value)| {
            *how == Method::PATCH && *at == id && buttons(body).iter().all(|button| button.2)
        };
        let log = seen.wait_for(|log| log.iter().any(|sent| closed(&sent)));
        let log = await_within(log, WAIT_CAP).await.unwrap();
        log.iter().find(closed).unwrap().2.clone()
    }

    #[cfg(test)]
    async fn closed_with(&self, id: u64, result: &str) {
        let card = self.disabled(id).await;
        assert!(card.to_string().contains(result), "{card}");
    }

    #[cfg(test)]
    async fn used_bash(&self, id: &str, command: &str) {
        await_within(self.keyed.notified(), WAIT_CAP).await;
        let used = json!({"tool_input":{"command":command},"tool_response":{"stdout":"ok"}});
        self.hook("PostToolUse", "Bash", Some(id), used).await;
    }

    #[cfg(test)]
    async fn press(&self, id: u64, card: &Value, index: usize) -> bool {
        assert!(!buttons(card)[index].2);
        let mut shown = message();
        shown["id"] = json!(id.to_string());
        let channel = self.rig.channel.to_string();
        let click: ComponentInteraction = serde_json::from_value(json!({
            "id":"9001","application_id":"99","type":3,"guild_id":"12",
            "data":{"custom_id":buttons(card)[index].1,"component_type":2},
            "channel_id":channel,"user":{"id":"77","username":"anyone","discriminator":null},
            "token":"t","version":1,"locale":"ko","entitlements":[],
            "authorizing_integration_owners":{},"attachment_size_limit":1,"message":shown
        }))
        .unwrap();
        super::super::session_choice::click(
            self.rig.pool(),
            &self.http,
            &click,
            &self.rig.shared.provider,
        )
        .await
        .unwrap()
    }

    pub fn keys(&self) -> Vec<String> {
        self.core.world().sessions[0].keys.clone()
    }

    pub fn posts(&self) -> usize {
        let sent = self.sent.borrow();
        sent.iter().filter(|(how, ..)| *how == Method::POST).count()
    }

    #[cfg(test)]
    fn order(&self, id: u64, says: &str, then: u64) -> bool {
        let sent = self.sent.borrow();
        let closed = sent.iter().position(|(how, at, body)| {
            *how == Method::PATCH && *at == id && body.to_string().contains(says)
        });
        let next = sent
            .iter()
            .position(|(how, at, _)| *how == Method::POST && *at == then);
        closed.is_some() && closed < next
    }

    #[cfg(test)]
    async fn renewed(&self, id: u64, old: &Value) -> Value {
        let edited = async {
            while buttons(&self.shown(id).await) == buttons(old) {
                tokio::task::yield_now().await;
            }
        };
        await_within(edited, WAIT_CAP).await;
        self.shown(id).await
    }

    pub async fn restart(&mut self, meanwhile: impl FnOnce(&mut CoreSession)) {
        self.relaunch(meanwhile).await;
        self.tick().await;
    }

    async fn relaunch(&mut self, meanwhile: impl FnOnce(&mut CoreSession)) {
        use super::super::turn_presence::activity::choice_window::CHOICE_WINDOWS;
        self.stop().await;
        if self.rig.shared.provider == ProviderKind::Claude {
            self.hook("Stop", "", None, json!({})).await;
        }
        CHOICE_WINDOWS.send_modify(|windows| drop(windows.remove(&self.rig.channel.get())));
        meanwhile(&mut self.core.world().sessions[0]);
        self.serving = tokio::spawn(super::super::session_choice::follow(
            Arc::downgrade(&self.rig.shared),
            self.rig.shared.provider.clone(),
        ));
    }

    async fn stop(&mut self) {
        if !self.serving.is_finished() {
            self.serving.abort();
            let _ = await_within(&mut self.serving, WAIT_CAP).await;
        }
    }
}

#[cfg(unix)]
#[test]
fn a_pending_folder_trust_window_notifies_the_channel_without_buttons_pg() {
    use super::super::turn_presence::activity::choice_window::CHOICE_WINDOWS;
    use crate::services::session_host::{HostKind, registry::attach_command};
    for (kind, id) in [
        (HostKind::HerdrCore, 86_030_048),
        (HostKind::Rex, 86_030_049),
    ] {
        with_desk(kind, (id, None), true, async |desk| {
            let _socket = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "HC_SOCKET",
                &desk.core.socket(),
            );
            desk.ask("permission", "trust this folder").await;
            let card = desk.card(Method::POST, 1, "Claude 권한 요청").await;
            let body = card.to_string();
            assert!(body.contains("폴더 신뢰 확인에서 멈췄어요."), "{card}");
            assert!(body.contains("이 폴더를 신뢰할지 확인해 주세요."), "{card}");
            assert!(
                body.contains(&desk.rig.name()) && body.contains("test-node"),
                "{card}"
            );
            assert!(!body.contains("버튼이 생겨요"), "{card}");
            let at = CHOICE_WINDOWS.borrow()[&id]
                .as_ref()
                .unwrap()
                .location
                .clone()
                .unwrap();
            assert!(!body.contains(&at.socket_addr), "{card}");
            if kind == HostKind::HerdrCore {
                assert!(
                    body.contains(&format!("hc attach {}", at.pane_id)),
                    "{card}"
                );
                let mut wrong = at.clone();
                wrong.pane_id = "t1;echo".into();
                assert!(attach_command(&wrong).is_none());
                wrong = at;
                wrong.socket_addr.push_str(".other");
                assert!(attach_command(&wrong).is_none());
            } else {
                assert!(
                    body.contains("같은 rex 서버의 터미널 목록")
                        && !body.contains("hc attach")
                        && !body.contains("rex focus"),
                    "{card}"
                );
            }
            assert!(buttons(&card).is_empty());
            desk.answerable(1).await;
            desk.tick().await;
            assert_eq!(desk.posts(), 1);
            assert!(desk.keys().is_empty());
        });
    }
}

#[cfg(unix)]
#[test]
fn a_permission_window_is_one_card_that_allows_once_or_refuses_pg() {
    use crate::services::session_host::HostKind;
    for (kind, id, escape) in [
        (HostKind::HerdrCore, 86_030_001, "esc"),
        (HostKind::Rex, 86_030_002, "escape"),
    ] {
        on_desk(kind, (id, None), async |desk| {
            desk.ask("auth", "approve Bash: make").await;
            desk.bash("t1", "make").await;
            desk.ask("permission", "approve Bash: make").await;
            let first = desk.shown(1).await;
            assert!(first.to_string().contains("Claude 권한 요청"), "{first}");
            let labels: Vec<_> = buttons(&first).into_iter().map(|it| it.0).collect();
            assert_eq!(labels, ["이번 한 번 허용", "거절"]);
            desk.tick().await;
            assert!(desk.press(1, &first, 0).await);
            assert!(!desk.press(1, &first, 1).await);
            desk.used_bash("t1", "make").await;
            desk.closed_with(1, "<@77>: 이번 한 번 허용했어요").await;
            assert_eq!(desk.keys(), ["1"]);

            desk.tick().await;
            desk.bash("t2", "make").await;
            desk.ask("permission", "approve Bash: make").await;
            let again = desk.shown(2).await;
            assert!(!desk.press(1, &first, 0).await);
            assert!(!desk.press(2, &first, 0).await);

            desk.bash("t3", "make test").await;
            desk.ask("permission", "approve Bash: make test").await;
            let last = desk.shown(3).await;
            assert!(desk.order(2, "창이 닫혔어요", 3));
            assert!(!desk.press(2, &again, 0).await);
            assert_eq!(desk.keys(), ["1"]);
            assert!(desk.press(3, &last, 1).await);
            let result = desk.disabled(3).await.to_string();
            assert!(result.contains("거절") && result.contains("창이 닫혔어요"));
            assert!(!result.contains("거절했어요"));
            assert_eq!(desk.keys(), ["1", escape]);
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
    use super::super::turn_presence::activity::tests::settled_reason;
    use super::super::turn_presence::supervisor::tests::LiveSupervisor;
    use crate::services::session_host::HostKind;
    use std::io::Write;
    for (id, kind) in [
        (86_031_414, HostKind::HerdrCore),
        (86_031_416, HostKind::Rex),
    ] {
        provider_desk(
            ProviderKind::Codex,
            kind,
            (id, Some(id - 1)),
            false,
            async |desk| {
                let core = desk.core;
                let shared = desk.rig.shared.clone();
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
                let args = json!({"questions":[{"question":"Choose one","options":[{"label":"Red"},{"label":"Blue"}]}]});
                append(
                    json!({"type":"response_item","payload":{"type":"function_call","call_id":"c",
                "name":"request_user_input","arguments":args.to_string()}}),
                );
                desk.core.world().sessions[0].ask("question", "");
                tick().await;
                let sync = desk.card(Method::PATCH, 7, "Choose one").await;
                desk.answerable(7).await;
                assert!(desk.press(7, &sync, 1).await);
                desk.disabled(7).await;
                assert!(desk.keys().ends_with(&["2".into(), "enter".into()]));
            },
        );
    }
}

#[cfg(unix)]
#[test]
fn a_question_card_gains_its_real_options_when_the_details_arrive_pg() {
    let kind = crate::services::session_host::HostKind::Rex;
    on_desk(kind, (86_030_003, None), async |desk| {
        let tool = "AskUserQuestion";
        let input = json!({"questions":[{"question":"Which color?","header":"Color",
            "multiSelect":false,"options":[
                {"label":"Red","description":"warm"},{"label":"Blue","description":"cool"}]}]});
        let asked = json!({"tool_input":input});
        desk.hook("PreToolUse", tool, Some("q1"), asked.clone())
            .await;
        desk.ask("question", "answer: Which color? (Red · Blue)")
            .await;
        let bare = desk.card(Method::POST, 1, "터미널에서 답해").await;
        assert!(bare.to_string().contains("Claude 질문"), "{bare}");
        assert!(buttons(&bare).is_empty());
        desk.answerable(1).await;
        desk.hook("PermissionRequest", tool, None, asked.clone())
            .await;
        let full = desk.card(Method::PATCH, 1, "Which color?").await;
        let labels: Vec<_> = buttons(&full).into_iter().map(|it| it.0).collect();
        assert_eq!(labels, ["1. Red", "2. Blue"]);
        desk.answerable(1).await;
        assert!(desk.press(1, &full, 1).await);
        await_within(desk.keyed.notified(), WAIT_CAP).await;
        let mut answered = asked;
        answered["tool_response"] = json!({"answers":{"Which color?":"Blue"}});
        desk.hook("PostToolUse", tool, Some("q1"), answered).await;
        desk.closed_with(1, "<@77>: 2. Blue").await;
        assert_eq!(desk.keys(), ["2"]);

        desk.tick().await;
        desk.bash("t1", "make").await;
        desk.bash("t2", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let twins = desk.card(Method::POST, 2, "터미널에서 답해").await;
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
        desk.hook("PermissionRequest", "Bash", None, bash).await;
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
        desk.ask("permission", "approve Bash: make").await;
        let card = desk.shown(1).await;
        assert!(
            card.to_string()
                .contains("Claude의 서브에이전트 Explore · 권한 요청"),
            "{card}"
        );
        assert!(card.to_string().contains("make"), "{card}");
        assert_eq!(
            buttons(&card).into_iter().map(|b| b.0).collect::<Vec<_>>(),
            ["이번 한 번 허용", "거절"]
        );
        assert!(desk.press(1, &card, 1).await);
        assert!(!desk.press(1, &card, 1).await);
        await_within(desk.keyed.notified(), WAIT_CAP).await;
        desk.closed_with(1, "거절").await;
        assert_eq!(desk.keys(), ["esc"]);

        desk.tick().await;
        desk.ask("question", "answer: Which color? (Red · Blue)")
            .await;
        let card = desk.shown(2).await;
        assert!(
            card.to_string()
                .contains("Claude의 서브에이전트 Review · 질문"),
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
        assert_eq!(desk.keys(), ["esc", "2"]);
    });
}

#[cfg(unix)]
#[test]
fn a_command_too_long_to_show_can_only_be_refused_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_004, None), async |desk| {
        desk.bash("t1", &format!("echo {}", "a".repeat(1_200)))
            .await;
        desk.ask("permission", "permission prompt").await;
        let card = desk.shown(1).await;
        assert!(card.to_string().contains("거절만 누를 수 있어요"));
        let labels: Vec<_> = buttons(&card).into_iter().map(|it| it.0).collect();
        assert_eq!(labels, ["거절"]);
    });
}

#[cfg(unix)]
#[test]
fn a_sent_answer_whose_effect_is_unseen_is_reported_and_never_resent_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_005, Some(86_030_027)), async |desk| {
        desk.core.world().on_key = None;
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let card = desk.shown(1).await;
        assert!(desk.press(1, &card, 0).await);
        desk.closed_with(1, "<@77>의 답을 보냈지만 결과를 확인하지 못했어요")
            .await;
        desk.tick().await;
        desk.core.world().sessions[0].report("working");
        desk.tick().await;
        desk.bash("t2", "ls").await;
        desk.ask("permission", "approve Bash: ls").await;
        desk.card(Method::POST, 2, "ls").await;
        assert_eq!((desk.keys(), desk.posts()), (vec!["1".to_owned()], 2));

        let second = desk.shown(2).await;
        assert!(desk.press(2, &second, 0).await);
        let sent = async {
            while desk.keys().len() < 2 {
                tokio::task::yield_now().await;
            }
        };
        await_within(sent, WAIT_CAP).await;
        desk.bash("t3", "pwd").await;
        desk.ask("permission", "approve Bash: pwd").await;
        desk.shown(3).await;
        assert!(desk.order(2, "결과를 확인하지 못했어요", 3));
        assert_eq!((desk.keys(), desk.posts()), (vec!["1".to_owned(); 2], 3));
    });
}

#[cfg(unix)]
#[test]
fn a_click_left_by_an_earlier_server_is_dropped_for_a_new_card_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_006, None), async |desk| {
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let old = desk.shown(1).await;
        desk.stop().await;
        assert!(desk.press(1, &old, 0).await);
        desk.serving = tokio::spawn(super::super::session_choice::follow(
            Arc::downgrade(&desk.rig.shared),
            ProviderKind::Claude,
        ));
        let new = desk.shown(2).await;
        assert!(desk.order(1, "서버가 다시 시작돼", 2));
        assert!(desk.keys().is_empty());
        assert!(!desk.press(1, &old, 0).await);
        assert!(desk.press(2, &new, 0).await);
        desk.used_bash("t1", "make").await;
        desk.closed_with(2, "<@77>: 이번 한 번 허용했어요").await;
        assert_eq!(desk.keys(), ["1"]);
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
            desk.bash("t1", "make").await;
            desk.ask("permission", "approve Bash: make").await;
            let old = desk.shown(1).await;
            desk.restart(|_| {}).await;
            let again = desk.renewed(1, &old).await;
            desk.restart(|_| {}).await;
            let kept = desk.renewed(1, &again).await;
            assert!(!desk.press(1, &old, 0).await);
            assert!(desk.press(1, &kept, 0).await);
            desk.used_bash("t1", "make").await;
            desk.closed_with(1, "<@77>: 이번 한 번 허용했어요").await;
            assert_eq!((desk.keys(), desk.posts()), (vec!["1".to_owned()], 1));

            desk.tick().await;
            let tool = "AskUserQuestion";
            let mut asked = json!({"tool_input":{"questions":[{"question":"Which color?",
                "options":[{"label":"Red"},{"label":"Blue"}]}]}});
            for hook in ["PreToolUse", "PermissionRequest"] {
                desk.hook(hook, tool, Some("q1"), asked.clone()).await;
            }
            let shown = "answer: Which color? (Red · Blue)";
            desk.ask("question", shown).await;
            let old = desk.shown(2).await;
            desk.restart(|_| {}).await;
            let kept = desk.renewed(2, &old).await;
            assert!(desk.press(2, &kept, 1).await);
            await_within(desk.keyed.notified(), WAIT_CAP).await;
            asked["tool_response"] = json!({"answers":{"Which color?":"Blue"}});
            desk.hook("PostToolUse", tool, Some("q1"), asked).await;
            desk.closed_with(2, "<@77>: 2. Blue").await;
            assert_eq!((desk.keys().join(" "), desk.posts()), ("1 2".to_owned(), 2));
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
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let old = desk.shown(1).await;
        desk.relaunch(|_| {}).await;
        let held = loop {
            let mut held = desk.rig.pool().begin().await.unwrap();
            sqlx::query("LOCK TABLE kv_meta IN ACCESS EXCLUSIVE MODE")
                .execute(&mut *held)
                .await
                .unwrap();
            CHOICE_REQUESTS.send_modify(|version| *version += 1);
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
        assert!(desk.press(1, &kept, 0).await);
        desk.used_bash("t1", "make").await;
        desk.closed_with(1, "<@77>: 이번 한 번 허용했어요").await;
        assert_eq!((desk.keys(), desk.posts()), (vec!["1".to_owned()], 1));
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
            desk.bash("t1", "make").await;
            desk.ask("permission", "approve Bash: make").await;
            desk.shown(1).await;
            desk.restart(|session| session.report("idle")).await;
            desk.closed_with(1, "서버가 다시 시작돼").await;
            assert_eq!(desk.posts(), 1);

            desk.bash("t2", "make").await;
            desk.ask("permission", "approve Bash: make").await;
            let old = desk.shown(2).await;
            desk.restart(|session| {
                session.report("working");
                session.ask("permission", "approve Bash: make");
            })
            .await;
            let bare = desk.card(Method::POST, 3, "터미널에서 답해").await;
            assert!(buttons(&bare).is_empty());
            assert!(desk.order(2, "서버가 다시 시작돼", 3));
            assert!(!desk.press(2, &old, 0).await);
            assert!(desk.keys().is_empty());
        });
    }
}

#[cfg(unix)]
#[test]
fn a_thread_answer_is_not_sent_once_another_node_owns_its_execution_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_007, Some(86_030_008)), async |desk| {
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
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
        assert!(desk.press(1, &card, 0).await);
        desk.tick().await;
        desk.card(Method::PATCH, 1, "더 확인할 수 없어").await;
        assert!(desk.keys().is_empty());
    });
}

#[cfg(unix)]
#[test]
fn only_one_root_call_with_the_displayed_command_can_be_answered_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_009, None), async |desk| {
        let input = json!({"tool_input":{"command":"make","description":"ls"}});
        desk.hook("PreToolUse", "Bash", Some("t1"), input.clone())
            .await;
        desk.hook("PermissionRequest", "Bash", None, input.clone())
            .await;
        desk.ask("permission", "approve Bash: ls").await;
        assert!(buttons(&desk.shown(1).await).is_empty());
        desk.hook("PreToolUse", "Bash", Some("t2"), input).await;
        desk.ask("permission", "approve Bash: make").await;
        assert!(buttons(&desk.shown(2).await).is_empty());
    });
}

#[cfg(unix)]
#[test]
fn terminal_wins_during_claim_pg() {
    let kind = crate::services::session_host::HostKind::Rex;
    on_desk(kind, (86_030_010, None), async |desk| {
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let card = desk.shown(1).await;
        desk.core.world().missed_status = Some("idle");
        assert!(desk.press(1, &card, 0).await);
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
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let card = desk.shown(1).await;
        assert!(desk.press(1, &card, 0).await);
        let result = desk.disabled(1).await;
        assert_eq!(desk.keys(), ["1"]);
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
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let old = desk.shown(1).await;
        desk.discord.lock().unwrap().patch = Some(Code::FORBIDDEN);
        desk.bash("t2", "ls").await;
        desk.ask("permission", "approve Bash: ls").await;
        let next = desk.shown(2).await;
        assert!(desk.order(1, "창이 닫혔어요", 2));
        assert!(
            buttons(&desk.disabled(1).await)
                .iter()
                .all(|button| button.2)
        );
        assert!(!desk.press(1, &old, 0).await);
        assert!(buttons(&next).iter().any(|button| !button.2));
    });
}

#[cfg(unix)]
#[test]
fn ended_block_retires_the_last_permission_pg() {
    let kind = crate::services::session_host::HostKind::Rex;
    on_desk(kind, (86_030_013, None), async |desk| {
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let old = desk.shown(1).await;
        desk.core.world().sessions[0].ended_in_open_block = true;
        desk.tick().await;
        desk.disabled(1).await;
        assert!(!desk.press(1, &old, 0).await);
        assert_eq!(desk.posts(), 1);
    });
}

#[cfg(unix)]
#[test]
fn edit_contents_are_not_public_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_014, None), async |desk| {
        let private = "patient@example.invalid";
        let input = json!({"tool_input":{"file_path":"contacts.txt","old_string":private,"new_string":"removed"}});
        desk.hook("PreToolUse", "Edit", Some("edit"), input.clone())
            .await;
        desk.hook("PermissionRequest", "Edit", None, input).await;
        desk.ask("permission", "approve Update: contacts.txt").await;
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
        assert_eq!(labels, ["거절"]);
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
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        await_within(entered.notified(), WAIT_CAP).await;
        desk.stop().await;
        let post = desk.card(Method::POST, 1, "make").await;
        release.notify_one();
        assert!(buttons(&post).iter().all(|button| button.2));
        assert!(post.to_string().contains("터미널에서 답해 주세요"));
    });
}

#[cfg(unix)]
#[test]
fn a_stopped_channel_retires_its_choices_pg() {
    use super::super::turn_presence::supervisor::tests::LiveSupervisor;
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_016, None), async |desk| {
        let supervisor = LiveSupervisor::new(
            desk.rig.shared.clone(),
            ProviderKind::Claude,
            desk.rig.channel.get(),
        );
        desk.bash("t1", "make").await;
        desk.core.world().sessions[0].ask("permission", "approve Bash: make");
        supervisor.tick().await;
        let posted = desk.card(Method::POST, 1, "").await;
        assert!(posted.to_string().contains("make"), "{posted}");
        let old = desk.shown(1).await;
        drop(supervisor);
        desk.closed_with(1, "더 확인할 수 없어").await;
        assert_eq!(desk.posts(), 1);
        assert!(!desk.press(1, &old, 0).await);
        assert!(desk.keys().is_empty());
    });
}

#[cfg(unix)]
#[test]
fn a_failed_command_can_be_asked_again_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_017, None), async |desk| {
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let first = desk.shown(1).await;
        assert!(desk.press(1, &first, 0).await);
        await_within(desk.keyed.notified(), WAIT_CAP).await;
        let failed = json!({"tool_input":{"command":"make"},"error":"Exit code 1"});
        desk.hook("PostToolUseFailure", "Bash", Some("t1"), failed)
            .await;
        desk.closed_with(1, "<@77>: 이번 한 번 허용했어요").await;
        desk.tick().await;
        desk.bash("t2", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let second = desk.shown(2).await;
        let labels: Vec<_> = buttons(&second).into_iter().map(|b| b.0).collect();
        assert_eq!(labels, ["이번 한 번 허용", "거절"]);

        desk.core.world().sessions[0].report("idle");
        desk.tick().await;
        desk.disabled(2).await;
        desk.bash("t3", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let third = desk.shown(3).await;
        assert!(!desk.press(2, &second, 0).await);
        assert!(desk.press(3, &third, 0).await);
        desk.used_bash("t3", "make").await;
        desk.closed_with(3, "<@77>: 이번 한 번 허용했어요").await;
        assert_eq!(desk.keys(), ["1", "1"]);
    });
}

#[cfg(unix)]
#[test]
fn a_host_that_misses_the_last_check_reopens_the_card_pg() {
    let kind = crate::services::session_host::HostKind::Rex;
    for (id, disconnect) in [(86_030_018, true), (86_030_019, false)] {
        on_desk(kind, (id, Some(86_030_020)), async |desk| {
            desk.bash("t1", "make").await;
            desk.ask("permission", "approve Bash: make").await;
            let old = desk.shown(1).await;
            desk.core.world().after_status = Some(if disconnect {
                |host| host.down = true
            } else {
                |host| host.status_unavailable = true
            });
            assert!(desk.press(1, &old, 0).await);
            let edit = desk.card(Method::PATCH, 1, "보내지").await;
            assert!(desk.keys().is_empty());
            assert!(edit.to_string().contains("다시 눌러 주세요"), "{edit}");
            desk.core.reachable(true);
            desk.core.world().status_unavailable = false;
            let reopened = desk.shown(1).await;
            assert!(!desk.press(1, &old, 0).await);
            assert!(desk.press(1, &reopened, 0).await);
            desk.used_bash("t1", "make").await;
            desk.closed_with(1, "<@77>: 이번 한 번 허용했어요").await;
            assert_eq!(desk.keys(), ["1"]);
        });
    }
}

#[cfg(unix)]
#[test]
fn partial_tool_details_allow_refusal_without_disclosing_inputs_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_021, None), async |desk| {
        let private = "patient@example.invalid";
        let url = format!("https://example.invalid/?q={private}");
        for (id, tool, target, input) in [
            (
                1,
                "Write",
                "contacts.txt",
                json!({"file_path":"contacts.txt","content":private}),
            ),
            (
                2,
                "WebFetch",
                url.as_str(),
                json!({"url":url,"prompt":private}),
            ),
            (3, "mcp__desk__lookup", private, json!({"query":private})),
        ] {
            let input = json!({"tool_input":input});
            desk.hook("PreToolUse", tool, Some(tool), input.clone())
                .await;
            desk.hook("PermissionRequest", tool, None, input).await;
            desk.ask("permission", &format!("approve {tool}: {target}"))
                .await;
            let card = desk.shown(id).await;
            let labels: Vec<_> = buttons(&card).into_iter().map(|b| b.0).collect();
            assert_eq!(labels, ["거절"]);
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
        }
    });
}

#[cfg(unix)]
#[test]
fn a_deleted_thread_needs_no_further_card_edit_pg() {
    let kind = crate::services::session_host::HostKind::HerdrCore;
    on_desk(kind, (86_030_022, Some(86_030_023)), async |desk| {
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let old = desk.shown(1).await;
        desk.discord.lock().unwrap().patch = Some(Code::NOT_FOUND);
        desk.core.world().sessions[0].report("idle");
        desk.tick().await;
        let settled = async {
            let query =
                "SELECT NOT EXISTS(SELECT 1 FROM kv_meta WHERE key LIKE 'session_choice:%')";
            while !sqlx::query_scalar::<_, bool>(query)
                .fetch_one(desk.rig.pool())
                .await
                .unwrap()
            {
                tokio::task::yield_now().await;
            }
        };
        await_within(settled, WAIT_CAP).await;
        assert!(!desk.press(1, &old, 0).await);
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
        desk.bash("t1", "make").await;
        desk.ask("permission", "approve Bash: make").await;
        let posted = desk.card(Method::POST, 1, "make").await;
        assert!(buttons(&posted).iter().all(|b| b.2));
        let saved = desk.shown(1).await;
        assert_eq!(desk.posts(), 1);
        assert!(desk.press(1, &saved, 0).await);
        desk.used_bash("t1", "make").await;
        desk.closed_with(1, "<@77>: 이번 한 번 허용했어요").await;
        assert_eq!(desk.keys(), ["1"]);
    });
}
