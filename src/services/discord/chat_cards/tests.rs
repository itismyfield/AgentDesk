use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::DiscordBotSettings;
use crate::test_support::wait::{WAIT_CAP, await_within};
use adk_discord::services::discord::a2ui::OPENUI;

fn sample() -> Surface {
    Surface::publication(&json!({"version":"1.0","createSurface":{
        "surfaceId":"report","catalogId":OPENUI,"dataModel":{"selected":[]},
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
    sent: Vec<Value>,
    multipart: Vec<u8>,
    callbacks: Vec<Value>,
    inputs: Vec<Value>,
    edits: Vec<Value>,
    delivery: Option<(Code, Value)>,
    patch: Option<Code>,
    hold: Option<(Arc<Notify>, Arc<Notify>)>,
}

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
async fn fixture() -> Fixture {
    fixture_for(sample().snapshot()).await
}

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
                    (Method::POST, "/api/v10/channels/42/messages") => m.sent.push(body),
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

impl Fixture {
    fn click(&self, revision: i64, index: usize) -> ComponentInteraction {
        serde_json::from_value(json!({
            "id":"9001","application_id":"99","type":3,
            "data":{"custom_id":format!("a2c:{}:{revision}:{index}",self.token),"component_type":2},
            "channel_id":"42","user":{"id":"9","username":"owner","discriminator":null},
            "token":"t","version":1,"locale":"ko","entitlements":[],
            "authorizing_integration_owners":{},"attachment_size_limit":1,"message":message()
        }))
        .unwrap()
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
        super::super::internal_api::with_scoped_for_tests(
            self.port,
            Some(self.pool.clone()),
            resume(&self.pool, &self.http, &self.token),
        )
        .await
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
        let m = f.mock.lock().unwrap();
        assert_eq!(
            m.inputs[idx - 1]["origin_id"],
            format!("a2ui:{}:r{}:{idx}", f.token, rev + 1)
        );
        assert!(
            m.edits[idx - 1]
                .to_string()
                .contains(&format!("a2c:{}:{}:2", f.token, rev + 1))
        );
    }
    f.mock.lock().unwrap().delivery = Some((Code::OK, json!({"delivery":"queued"})));
    let mut select = f.click(2, 3);
    select.data.kind = Kind::StringSelect {
        values: vec!["Y".into()],
    };
    assert!(
        accept(&f.pool, &select, "claude", |_, _| true)
            .await
            .unwrap()
            .is_some()
    );
    f.recover().await.unwrap();
    {
        let m = f.mock.lock().unwrap();
        assert!(m.inputs[2]["text"].as_str().unwrap().contains("select"));
        assert!(
            m.edits[2]
                .to_string()
                .contains(&format!("a2c:{}:3:3", f.token))
        );
        assert!(m.edits[2].to_string().contains("\"default\":true"));
    }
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
        let parts = &m.edits[0]["components"][0]["components"];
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
        f.check("unknown", 0, "active").await;
        f.recover().await.unwrap();
        assert!(!f.press(1, 2).await);
        assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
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
        f.recover().await.unwrap();
        if code == Code::OK {
            f.check("confirmed", 1, "active").await;
        } else {
            f.check("confirmed", 0, "closed").await;
        }
        assert_eq!(f.mock.lock().unwrap().inputs.len(), 1);
        assert_eq!(f.mock.lock().unwrap().edits.len(), 2);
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
            .block_on(async {
                modal_roundtrip(false).await;
                modal_roundtrip(true).await;
            });
    });
}

#[cfg(unix)]
async fn modal_roundtrip(with_choices: bool) {
    use crate::services::discord::{
        make_shared_data_for_tests_with_storage, router, tui_prompt_relay::relay_e2e::discord_mock,
    };
    use poise::serenity_prelude::{Event, FullEvent, GatewayEvent, Interaction};
    let mut config = crate::config::Config::default();
    config.agents=serde_yaml::from_str("[{id: relay, name: Relay, provider: claude, channels: {claude: {id: '41', a2ui_enabled: true}}}]").unwrap();
    crate::config_live_reload::install(config);
    let mut card = json!({"version":"1.0","createSurface":{"surfaceId":"survey","catalogId":OPENUI,
        "components":[{"id":"root","component":"Modal","title":"의견","label":"입력",
            "fields":[{"id":"comment","label":"내용"}]}]}});
    if with_choices {
        let fields = card["createSurface"]["components"][0]["fields"]
            .as_array_mut()
            .unwrap();
        fields.extend([
            json!({"id":"amount","label":"Amount","type":"number","value":7}),
            json!({"id":"status","label":"Status","type":"select","value":"ok","options":[{"label":"OK","value":"ok"},{"label":"Check","value":"check"}]}),
        ]);
    }
    let f = fixture_for(card).await;
    let body = f.mock.lock().unwrap().sent[0].clone();
    assert_eq!(
        body["components"][0]["components"][0]["components"][0]["custom_id"],
        format!("a2m:{}:0:0", f.token)
    );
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
    button.data.custom_id = format!("a2m:{}:0:0", f.token);
    let event = FullEvent::InteractionCreate {
        interaction: Interaction::Component(button),
    };
    Box::pin(router::handle_event(&ctx, &event, &data))
        .await
        .unwrap();
    let callback = f.mock.lock().unwrap().callbacks[0].clone();
    assert_eq!(callback["type"], 9);
    if with_choices {
        assert_eq!(callback["data"]["components"][0]["type"], 18);
        assert_eq!(callback["data"]["components"][2]["component"]["type"], 3);
    } else {
        assert_eq!(callback["data"]["components"][0]["type"], 1);
        assert_eq!(
            callback["data"]["components"][0]["components"][0]["type"],
            4
        );
    }
    let submission = |user: u64, id: u64, status: &str| {
        let components = if with_choices {
            json!([
                {"type":18,"id":3,"component":{"type":3,"custom_id":"status","values":[status]}},
                {"type":18,"id":2,"component":{"type":4,"custom_id":"amount","value":"15.25"}},
                {"type":18,"id":1,"component":{"type":4,"custom_id":"comment","value":"확인"}}
            ])
        } else {
            json!([{"type":1,"components":[{"type":4,"custom_id":"comment","value":"확인"}]}])
        };
        let frame = json!({"op":0,"s":id,"t":"INTERACTION_CREATE","d":{
            "id":id.to_string(),"application_id":"99","type":5,"guild_id":"12",
            "data":{"custom_id":callback["data"]["custom_id"],"components":components},
            "channel_id":"42","user":{"id":user.to_string(),"username":"u","discriminator":null},
            "token":"t","version":1,"locale":"ko","entitlements":[],
            "attachment_size_limit":1,"message":message()
        }});
        let decoded: GatewayEvent = serde_json::from_value(frame).unwrap();
        let GatewayEvent::Dispatch(_, Event::InteractionCreate(event)) = decoded else {
            panic!("modal gateway dispatch missing");
        };
        if with_choices {
            let modal = event.interaction.as_modal_submit().unwrap();
            assert_eq!(
                modal.data.components[0].component.as_ref().unwrap()["values"],
                json!([status])
            );
        }
        FullEvent::InteractionCreate {
            interaction: event.interaction,
        }
    };
    super::super::internal_api::with_scoped_for_tests(f.port, Some(f.pool.clone()), async {
        Box::pin(router::handle_event(
            &ctx,
            &submission(10, 9002, "ok"),
            &data,
        ))
        .await
        .unwrap();
        assert!(f.mock.lock().unwrap().inputs.is_empty());
        if with_choices {
            Box::pin(router::handle_event(
                &ctx,
                &submission(9, 9005, "unknown"),
                &data,
            ))
            .await
            .unwrap();
            assert!(f.mock.lock().unwrap().inputs.is_empty());
        }
        let (a, b) = (submission(9, 9003, "check"), submission(9, 9004, "check"));
        tokio::try_join!(
            Box::pin(router::handle_event(&ctx, &a, &data)),
            Box::pin(router::handle_event(&ctx, &b, &data))
        )
        .unwrap();
    })
    .await;
    {
        let m = f.mock.lock().unwrap();
        assert_eq!(m.callbacks.len(), if with_choices { 5 } else { 4 });
        assert!(
            m.callbacks[1..]
                .iter()
                .all(|c| c["type"] == 5 && c["data"]["flags"] == 64)
        );
        assert_eq!(m.inputs.len(), 1);
        assert_eq!(
            m.inputs[0]["origin_id"],
            format!("a2ui-modal:{}:r1:0", f.token)
        );
        let expected = if with_choices {
            json!({"comment":"확인","amount":15.25,"status":"check"})
        } else {
            json!({"comment":"확인"})
        };
        assert_eq!(m.inputs[0]["text"], expected.to_string());
    }
    gateway.abort();
    drop(data);
    f.finish().await;
}

#[test]
fn modal_choice_and_number_validate_raw_values() {
    let surface=Surface::publication(&json!({"version":"1.0","createSurface":{"surfaceId":"modal","catalogId":OPENUI,
        "components":[{"id":"root","component":"Modal","title":"Report","label":"Edit","fields":[
            {"id":"comment","label":"Comment","value":"before"},
            {"id":"amount","label":"Amount","type":"number","value":15.25},
            {"id":"status","label":"Status","type":"select","value":"ok",
                "options":[{"label":"OK","value":"ok","description":"all good"},{"label":"Check","value":"check"}]}
        ]}]}})).unwrap();
    let rendered = surface.card("test", 0, false).unwrap();
    let Control::Modal {
        data: schema,
        numbers,
        ..
    } = rendered.controls.values().next().unwrap()
    else {
        panic!("expected modal");
    };
    let fields = schema["components"].as_array().unwrap();
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0]["component"]["value"], "before");
    assert_eq!(fields[1]["component"]["value"], "15.25");
    assert_eq!(fields[2]["type"], 18);
    assert_eq!(fields[2]["component"]["type"], 3);
    assert_eq!(fields[2]["component"]["options"][0]["default"], true);
    assert_eq!(
        fields[2]["component"]["options"][0]["description"],
        "all good"
    );
    let wire = json!([
        {"type":18,"id":3,"component":{"type":3,"custom_id":"status","values":["ok"]}},
        {"type":18,"id":2,"component":{"type":4,"custom_id":"amount","value":"-1,245.25"}},
        {"type":18,"id":1,"component":{"type":4,"custom_id":"comment","value":"done"}}
    ]);
    assert_eq!(
        modal_values(schema, numbers, &wire),
        Some(json!({"amount":-1245.25,"comment":"done","status":"ok"}))
    );
    for (index, field, bad) in [
        (0, "values", json!([])),
        (0, "values", json!(["bad"])),
        (0, "values", json!(["ok", "check"])),
        (0, "custom_id", json!("amount")),
        (0, "type", json!(4)),
        (1, "value", json!("1,2")),
        (1, "value", json!("NaN")),
        (1, "value", json!("")),
        (2, "value", json!("")),
    ] {
        let mut rejected = wire.clone();
        rejected[index]["component"][field] = bad;
        assert!(modal_values(schema, numbers, &rejected).is_none());
    }
    for (raw, expected) in [
        ("1,000", json!(1000)),
        ("-.5", json!(-0.5)),
        ("1.25", json!(1.25)),
    ] {
        assert_eq!(modal_number(raw), Some(expected));
    }
}
