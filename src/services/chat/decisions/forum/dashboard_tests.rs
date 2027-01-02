use crate::services::chat::decisions::followup::OPINION_DELIVERED;
use crate::services::chat::outbound::bot_http;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, header};
use tower::ServiceExt;

use super::*;
use crate::domain::provider::ProviderKind;
use crate::services::chat::{Data, input, pg_wakeup, user_pairing};
use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

mod mobile_devices;

const PAIRINGS: &str = "/user-session/pairings";
const SESSION: &str = "/user-session";
const INBOX: &str = "/decision-inbox";

struct Reply {
    status: StatusCode,
    body: Value,
    headers: HeaderMap,
}

impl Reply {
    fn reason(&self) -> &str {
        self.body["context"]["reason"].as_str().unwrap_or("")
    }

    fn cookies(&self) -> Vec<String> {
        let cookies = self.headers.get_all(header::SET_COOKIE).iter();
        cookies
            .map(|value| value.to_str().unwrap().to_string())
            .collect()
    }

    fn issued(&self, name: &str) -> String {
        let cookies = self.cookies();
        let cookie = cookies.iter().find(|cookie| cookie.starts_with(name));
        cookie.unwrap().split(';').next().unwrap().to_string()
    }
}

async fn http(app: &Router, (method, path): (&str, &str), cookie: &str, body: Value) -> Reply {
    http_with(app, (method, path), cookie, body, &[]).await
}

async fn http_with(
    app: &Router,
    (method, path): (&str, &str),
    cookie: &str,
    body: Value,
    extra: &[(&str, &str)],
) -> Reply {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", "Bearer dashboard-fixture")
        .header("content-type", "application/json")
        .header("cookie", cookie)
        .header("host", "localhost");
    if !extra.iter().any(|(name, _)| *name == "origin") {
        request = request.header("origin", "https://localhost");
    }
    for (name, value) in extra {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from(body.to_string())).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1 << 20).await.unwrap();
    Reply {
        status: parts.status,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        headers: parts.headers,
    }
}

struct Opened {
    path: String,
    id: Value,
    cookie: String,
}

impl Rig {
    fn api(&self, owner: Option<u64>) -> Router {
        self.api_with(owner, crate::config::MobileConfig::default())
    }

    fn api_with(&self, owner: Option<u64>, mobile: crate::config::MobileConfig) -> Router {
        self.api_on(owner, mobile, None)
    }

    fn api_on(
        &self,
        owner: Option<u64>,
        mobile: crate::config::MobileConfig,
        registry: Option<Arc<HealthRegistry>>,
    ) -> Router {
        let mut config = crate::config::Config::default();
        config.mobile = mobile;
        config.discord.owner_id = owner;
        config.server.auth_token = Some("dashboard-fixture".into());
        crate::server::routes::api_router_with_pg(
            config,
            crate::eventbus::new_broadcast(),
            Default::default(),
            registry,
            Some(self.pool.clone()),
        )
    }

    fn start_bot(&self) {
        self.run_pairings(&self.registry, &self.shared);
    }

    async fn bot(&self, id: u64) -> Arc<SharedData> {
        let shared =
            chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(self.pool.clone()));
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = Some(OWNER);
            settings.allowed_channel_ids = vec![CHANNEL];
        }
        let mut ctx = bot_http::context(&self.shared.http).unwrap().clone();
        ctx.cache = Arc::new(serenity::cache::Cache::new());
        let mut ready: serenity::ReadyEvent = serde_json::from_value(json!({
            "v": 10, "guilds": [], "session_id": "bot", "shard": [0, 1],
            "user": {"id": id.to_string(), "username": "bot", "discriminator": "0",
                     "avatar": null, "bot": true},
            "resume_gateway_url": "ws://127.0.0.1:1",
            "application": {"id": id.to_string(), "flags": 0},
        }))
        .unwrap();
        ctx.cache.update(&mut ready);
        assert!(shared.http.gateway.set(bot_http::connection(ctx)).is_ok());
        let ordering = std::sync::atomic::Ordering::SeqCst;
        shared.bot_connected.store(true, ordering);
        shared
    }

    async fn node(&self) -> (Arc<HealthRegistry>, Arc<SharedData>) {
        let shared = self.bot(discord_mock::BOT_ID).await;
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        registry.register("claude".into(), shared.clone()).await;
        (registry, shared)
    }

    async fn second_bot(&self) -> (Arc<HealthRegistry>, Arc<SharedData>) {
        let (registry, shared) = self.node().await;
        self.run_pairings(&registry, &shared);
        (registry, shared)
    }

    fn run_pairings(&self, registry: &Arc<HealthRegistry>, bot: &Arc<SharedData>) {
        let (pool, registry, bot) = (self.pool.clone(), registry.clone(), Arc::downgrade(bot));
        tokio::spawn(async move {
            let mut wake = pg_wakeup::subscribe(&pool, pg_wakeup::Topic::UserPairing);
            while let Some(bot) = bot.upgrade() {
                let _ = user_pairing::sweep(&pool, &registry, &bot, discord_mock::BOT_ID).await;
                drop(bot);
                wake.changed().await;
            }
        });
    }

    async fn pairing_turn(&self, registry: &HealthRegistry, bot: &SharedData) {
        let ctx = bot_http::context(&bot.http).unwrap();
        let id = ctx.cache.current_user().id.get();
        user_pairing::sweep(&self.pool, registry, bot, id)
            .await
            .unwrap();
    }

    async fn open(&self, app: &Router) -> Opened {
        let opened = http(app, ("POST", PAIRINGS), "", json!({})).await;
        assert_eq!(opened.status, 201, "{}", opened.body);
        let id = opened.body["pairing"]["pairing_id"].clone();
        Opened {
            path: format!("{PAIRINGS}/{}", id.as_str().unwrap()),
            id,
            cookie: opened.issued("adk_pairing"),
        }
    }

    async fn dm_settled(&self, app: &Router, opened: &Opened) -> Value {
        let settled = poll_within(
            async || {
                let seen = http(app, ("GET", &opened.path), &opened.cookie, Value::Null).await;
                let pairing = seen.body["pairing"].clone();
                match pairing["dm_state"] == "pending" {
                    true => Err(pairing.to_string()),
                    false => Ok(pairing),
                }
            },
            WAIT_CAP,
            "pairing DM",
        );
        settled.await.unwrap()
    }

    fn buttons(&self) -> [String; 2] {
        let forum = self.mock.lock().unwrap();
        let row = &forum.dms.last().unwrap()["components"][0]["components"];
        [0, 1].map(|index| row[index]["custom_id"].as_str().unwrap().to_string())
    }

    async fn press(&self, custom_id: &str, user: u64, bot: bool) {
        let click = serde_json::from_value(json!({
            "id": "9100", "application_id": discord_mock::BOT_ID.to_string(), "type": 3,
            "data": {"custom_id": custom_id, "component_type": 2},
            "channel_id": DM.to_string(), "token": "t", "version": 1, "locale": "ko",
            "user": {"id": user.to_string(), "username": "someone", "discriminator": null,
                     "bot": bot},
            "entitlements": [], "authorizing_integration_owners": {}, "attachment_size_limit": 1,
            "message": message_json(1, discord_mock::BOT_ID, ""),
        }))
        .unwrap();
        self.gateway(serenity::FullEvent::InteractionCreate {
            interaction: serenity::Interaction::Component(click),
        })
        .await;
    }

    async fn gateway(&self, event: serenity::FullEvent) {
        let data = Data {
            shared: self.shared.clone(),
            token: "test-token".into(),
            provider: ProviderKind::Claude,
        };
        let ctx = bot_http::context(&self.shared.http).unwrap();
        input::handle_event(ctx, &event, &data).await.unwrap();
    }

    async fn login(&self, app: &Router) -> String {
        let opened = self.open(app).await;
        assert_eq!(self.dm_settled(app, &opened).await["dm_state"], "sent");
        self.press(&self.buttons()[0], OWNER, false).await;
        let proof = json!({"pairing_id": opened.id});
        let session = http(app, ("POST", SESSION), &opened.cookie, proof).await;
        assert_eq!(session.status, 200, "{}", session.body);
        session.issued("adk_user_session")
    }

    async fn sql(&self, statement: &'static str) {
        sqlx::query(statement).execute(&self.pool).await.unwrap();
    }

    async fn count(&self, statement: &'static str) -> i64 {
        let count = sqlx::query_scalar(statement).fetch_one(&self.pool);
        count.await.unwrap()
    }

    async fn deliver_pending(&self, id: Uuid) {
        let events = store::pending(&self.pool, id).await.unwrap();
        assert_eq!(events.len(), 1);
        let (event, text) = &events[0];
        let approved = decisions::load_event(&self.pool, *event).await.unwrap();
        assert!(approved.unwrap().approves(text));
        let reserved = decisions::reserve_first_attempt(&self.pool, *event, "ticket").await;
        assert!(reserved.unwrap());
        assert!(decisions::begin_write(&self.pool, *event).await.unwrap());
        let done = (AttemptState::MayHaveSent, AttemptState::Delivered);
        let moved = decisions::advance(&self.pool, *event, done, None, None).await;
        assert!(moved.unwrap());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_button_is_answered_only_by_the_seat_that_owns_its_request_pg() {
    let rig = Rig::new().await;
    let id = rig.ask().await;
    rig.sweep().await;
    let open = rig.read(id).await;
    let posted = open.publication.forum_thread_id.as_deref().unwrap();
    let posted = serenity::ChannelId::new(posted.parse().unwrap());
    let unknown = serenity::ChannelId::new(posted.get() + 1);
    for (thread, allowed, answered) in [
        (unknown, CHANNEL, 0),
        (posted, CHANNEL + 90, 0),
        (posted, CHANNEL, 1),
    ] {
        rig.shared.settings.write().await.allowed_channel_ids = vec![allowed];
        let mut pressed = click(&open, OWNER, &open.button_handles[1], 800);
        pressed.guild_id = Some(serenity::GuildId::new(GUILD));
        pressed.channel_id = thread;
        rig.gateway(serenity::FullEvent::InteractionCreate {
            interaction: serenity::Interaction::Component(pressed),
        })
        .await;
        assert_eq!(rig.mock.lock().unwrap().callbacks, answered);
    }
    assert_eq!(rig.read(id).await.selected_option, Some(2));
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_pairing_by_dm_button_gives_only_the_asking_browser_one_session_pg() {
    let rig = Rig::new().await;
    let app = rig.api(Some(OWNER));
    rig.start_bot();
    let other_node = rig.second_bot().await;
    let foreign = [("origin", "https://other")];
    let refused = http_with(&app, ("POST", PAIRINGS), "", json!({}), &foreign).await;
    assert_eq!(
        (refused.status, refused.reason()),
        (StatusCode::FORBIDDEN, "origin_mismatch")
    );

    let opened = rig.open(&app).await;
    let pairing = rig.dm_settled(&app, &opened).await;
    assert_eq!(pairing["dm_state"], "sent");
    let code = pairing["display_code"].as_str().unwrap();
    assert!((10..=99).contains(&code.parse::<u8>().unwrap()));
    let dm = rig.mock.lock().unwrap().dms[0].clone();
    assert!(dm["content"].as_str().unwrap().contains(code), "{dm}");
    let labels = &dm["components"][0]["components"];
    assert_eq!(labels[0]["label"], "이 기기 연결");
    assert_eq!(labels[1]["label"], "거절");

    let again = http(&app, ("POST", PAIRINGS), &opened.cookie, json!({})).await;
    assert_eq!(again.status, 200);
    assert_eq!(again.body["pairing"]["pairing_id"], opened.id);

    let proof = json!({"pairing_id": opened.id});
    for browser in ["", "adk_pairing=another-browser"] {
        let read = http(&app, ("GET", &opened.path), browser, Value::Null).await;
        let take = http(&app, ("POST", SESSION), browser, proof.clone()).await;
        let unknown = format!("{PAIRINGS}/{}", Uuid::new_v4());
        let unknown = http(&app, ("GET", &unknown), browser, Value::Null).await;
        for reply in [read, take, unknown] {
            assert_eq!(reply.status, 403);
            assert_eq!(reply.reason(), "pairing_browser_mismatch");
        }
    }

    let [approve, _] = rig.buttons();
    rig.press(&approve, STRANGER, false).await;
    rig.press(&approve, OWNER, true).await;
    let early = http(&app, ("POST", SESSION), &opened.cookie, proof.clone()).await;
    assert_eq!(
        (early.status, early.reason()),
        (StatusCode::CONFLICT, "pairing_pending")
    );
    assert!(rig.mock.lock().unwrap().edits.is_empty());

    rig.press(&approve, OWNER, false).await;
    {
        let forum = rig.mock.lock().unwrap();
        assert_eq!(forum.edits.len(), 1);
        assert_eq!(forum.edits[0]["components"], json!([]));
    }
    let take = || http(&app, ("POST", SESSION), &opened.cookie, proof.clone());
    let (one, two) = tokio::join!(take(), take());
    let (won, lost) = if one.status == 200 {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!(won.status, 200, "{}", won.body);
    assert_eq!(
        (lost.status, lost.reason()),
        (StatusCode::CONFLICT, "pairing_already_used")
    );
    assert_eq!(rig.count("SELECT COUNT(*) FROM user_sessions").await, 1);
    assert_eq!(won.body["user"]["role"], "owner");
    assert_eq!(won.headers["cache-control"], "no-store");
    assert!(won.headers.get("etag").is_none());
    let cookies = won.cookies();
    let session = cookies
        .iter()
        .find(|c| c.starts_with("adk_user_session="))
        .unwrap();
    for part in [
        "HttpOnly",
        "SameSite=Strict",
        "Path=/api",
        "Max-Age=7776000",
        "Secure",
    ] {
        assert!(session.contains(part), "{part}");
    }
    let cleared = cookies
        .iter()
        .find(|c| c.starts_with("adk_pairing=;"))
        .unwrap();
    assert!(cleared.contains("Max-Age=0"), "{cleared}");

    let stored: String = sqlx::query_scalar(
        "SELECT CONCAT((SELECT jsonb_agg(to_jsonb(p)) FROM user_session_pairings p),
                       (SELECT jsonb_agg(to_jsonb(s)) FROM user_sessions s))",
    )
    .fetch_one(&rig.pool)
    .await
    .unwrap();
    let token = won.issued("adk_user_session");
    for secret in [&opened.cookie, &token, &approve] {
        let secret = secret.rsplit(['=', ':']).next().unwrap();
        assert!(secret.len() == 64 && !stored.contains(secret));
        assert!(!won.body.to_string().contains(secret));
    }
    assert_eq!(rig.mock.lock().unwrap().dms.len(), 1);
    let recipients = rig.mock.lock().unwrap().dm_recipients.clone();
    assert_eq!(recipients, [OWNER.to_string()]);

    let shown = http(&app, ("GET", SESSION), &token, Value::Null).await;
    assert_eq!(shown.body["authenticated"], true);
    assert!(shown.cookies().is_empty());
    let revoked = http(&app, ("DELETE", SESSION), &token, Value::Null).await;
    assert_eq!(revoked.body, json!({"revoked": true}));
    let shown = http(&app, ("GET", SESSION), &token, Value::Null).await;
    assert_eq!(shown.body["authenticated"], false);
    drop(other_node);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_pairing_rejected_expired_failed_and_repeated_requests_give_no_session_pg() {
    let rig = Rig::new().await;
    let app = rig.api(Some(OWNER));
    let unowned = http(&rig.api(None), ("POST", PAIRINGS), "", json!({})).await;
    assert_eq!(unowned.status, 503);
    assert_eq!(unowned.reason(), "owner_not_configured");
    rig.start_bot();

    let rejected = rig.open(&app).await;
    rig.dm_settled(&app, &rejected).await;
    let [approve, reject] = rig.buttons();
    rig.press(&reject, OWNER, false).await;
    rig.press(&approve, OWNER, false).await;
    let expired = rig.open(&app).await;
    rig.dm_settled(&app, &expired).await;
    rig.press(&rig.buttons()[0], OWNER, false).await;
    let changed = json!({"pairing_id": expired.id});
    let other_owner = rig.api(Some(STRANGER));
    let changed = http(&other_owner, ("POST", SESSION), &expired.cookie, changed).await;
    assert_eq!(
        (changed.status, changed.reason()),
        (StatusCode::FORBIDDEN, "owner_required")
    );
    rig.sql("UPDATE user_session_pairings SET expires_at = NOW() WHERE state = 'approved'")
        .await;

    rig.mock.lock().unwrap().refuse_dm = true;
    let failed = rig.open(&app).await;
    assert_eq!(rig.dm_settled(&app, &failed).await["dm_state"], "failed");
    for (opened, status, reason, state) in [
        (&rejected, 403, "pairing_rejected", "rejected"),
        (&expired, 410, "pairing_expired", "expired"),
        (&failed, 409, "pairing_pending", "pending"),
    ] {
        let proof = json!({"pairing_id": opened.id});
        let taken = http(&app, ("POST", SESSION), &opened.cookie, proof).await;
        assert_eq!((taken.status.as_u16(), taken.reason()), (status, reason));
        let seen = http(&app, ("GET", &opened.path), &opened.cookie, Value::Null).await;
        assert_eq!(seen.body["pairing"]["state"], state);
    }
    let fourth = http(&app, ("POST", PAIRINGS), "", json!({})).await;
    assert_eq!(fourth.status, 429);
    assert_eq!(fourth.reason(), "pairing_rate_limited");
    let wait: u64 = fourth.headers["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=600).contains(&wait));
    rig.sql("UPDATE user_session_pairings SET created_at = NOW() - INTERVAL '11 minutes'")
        .await;
    let retried = http(&app, ("POST", PAIRINGS), &failed.cookie, json!({})).await;
    assert_eq!(retried.status, 201, "a failed DM is asked again");
    assert_ne!(retried.body["pairing"]["pairing_id"], failed.id);
    assert_eq!(rig.count("SELECT COUNT(*) FROM user_sessions").await, 0);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_other_dm_buttons_and_dm_messages_stay_unhandled_pg() {
    let rig = Rig::new().await;
    let id = rig.ask().await;
    rig.sweep().await;
    let handle = rig.read(id).await.button_handles[0].clone();
    rig.press(&handle, OWNER, false).await;
    let mut message = discord_mock::user_message(9200, "안녕");
    message.author.id = serenity::UserId::new(OWNER);
    message.channel_id = serenity::ChannelId::new(DM);
    message.guild_id = None;
    rig.gateway(serenity::FullEvent::Message {
        new_message: message,
    })
    .await;
    assert_eq!(rig.read(id).await.lifecycle, Lifecycle::Open);
    {
        let forum = rig.mock.lock().unwrap();
        assert_eq!(forum.callbacks, 0);
        assert!(forum.edits.is_empty());
        assert!(forum.dms.is_empty());
    }
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_session_renews_once_a_day_and_never_after_it_ended_pg() {
    let rig = Rig::new().await;
    let app = rig.api(Some(OWNER));
    rig.start_bot();
    let token = rig.login(&app).await;
    let id = rig.ask().await;
    rig.sweep().await;
    let select = format!("{INBOX}/{id}/selection");
    let row = "SELECT xmin::TEXT FROM user_sessions";
    let version =
        async || -> String { sqlx::query_scalar(row).fetch_one(&rig.pool).await.unwrap() };
    let hundred = async || {
        let calls = (0..100).map(|_| http(&app, ("GET", SESSION), &token, Value::Null));
        let replies = futures::future::join_all(calls).await;
        let signed = |reply: &&Reply| reply.body["authenticated"] == true;
        assert_eq!(replies.iter().filter(signed).count(), 100);
        let cookies = replies.iter().flat_map(Reply::cookies);
        cookies.collect::<Vec<_>>()
    };
    let before = version().await;
    assert!(hundred().await.is_empty());
    assert_eq!(version().await, before);

    rig.sql("UPDATE user_sessions SET renewed_at = NOW() - INTERVAL '25 hours', expires_at = NOW() + INTERVAL '1 day'").await;
    let reissued = hundred().await;
    assert_eq!(reissued.len(), 1);
    assert!(reissued[0].starts_with(&token));
    assert!(reissued[0].contains("Max-Age=7776000") && reissued[0].contains("Secure"));
    let renewed = "SELECT COUNT(*) FROM user_sessions
                   WHERE expires_at > NOW() + INTERVAL '89 days'";
    assert_eq!(rig.count(renewed).await, 1);

    rig.sql("UPDATE user_sessions SET renewed_at = NOW() - INTERVAL '25 hours'")
        .await;
    let pairing = http(&app, ("POST", PAIRINGS), &token, json!({})).await;
    assert_eq!(pairing.status, 201);
    assert_eq!(pairing.issued("adk_user_session"), token);
    assert!(!pairing.issued("adk_pairing").is_empty());
    assert!(hundred().await.is_empty());

    rig.sql("UPDATE user_sessions SET renewed_at = NOW() - INTERVAL '25 hours'")
        .await;
    let bad = http(
        &app,
        ("POST", &select),
        &token,
        json!({"option_ordinal": 9}),
    )
    .await;
    assert_eq!(
        (bad.status, bad.reason()),
        (StatusCode::UNPROCESSABLE_ENTITY, "option_not_found")
    );
    assert_eq!(
        bad.cookies().len(),
        1,
        "a refused write still reissues its renewed cookie"
    );
    let least = json!({"option_ordinal": i64::MIN});
    let least = http(&app, ("POST", &select), &token, least).await;
    assert_eq!(least.reason(), "option_not_found");

    rig.sql("UPDATE user_sessions SET renewed_at = NOW() - INTERVAL '25 hours'")
        .await;
    let pick = json!({"option_ordinal": 1});
    let held = version().await;
    let other_owner = rig.api(Some(STRANGER));
    let shown = http(&other_owner, ("GET", SESSION), &token, Value::Null).await;
    assert_eq!(shown.body["authenticated"], false);
    let denied = http(&other_owner, ("POST", &select), &token, pick.clone()).await;
    assert_eq!(
        (denied.status, denied.reason()),
        (StatusCode::FORBIDDEN, "owner_required")
    );
    assert_eq!(version().await, held);
    for end in [
        "UPDATE user_sessions SET revoked_at = NOW()",
        "UPDATE user_sessions SET revoked_at = NULL, expires_at = NOW()",
    ] {
        sqlx::query(end).execute(&rig.pool).await.unwrap();
        let held = version().await;
        let denied = http(&app, ("POST", &select), &token, pick.clone()).await;
        assert_eq!(denied.status, 403);
        assert_eq!(denied.reason(), "user_session_required");
        assert!(denied.cookies().is_empty());
        assert_eq!(version().await, held);
    }
    assert_eq!(rig.read(id).await.lifecycle, Lifecycle::Open);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_records_several_or_no_options_of_a_multi_pick_pg() {
    let rig = Rig::new().await;
    let app = rig.api(Some(OWNER));
    rig.start_bot();
    let token = rig.login(&app).await;
    let options = json!([{"label": "가"}, {"label": "나", "recommended": true}, {"label": "다"}]);
    let asked = json!({"multiple": true, "options": options});
    let id = rig.ask_with(asked).await;
    rig.sweep().await;
    let detail = format!("{INBOX}/{id}");
    let select = format!("{detail}/selection");
    let choose = async |body: Value| http(&app, ("POST", &select), &token, body).await;
    let shown = http(&app, ("GET", &detail), "", Value::Null).await;
    let shown = &shown.body["decision"];
    assert_eq!(shown["multiple"], true);
    assert_eq!(shown["options"][1]["recommended"], true);
    for (body, status, reason) in [
        (json!({}), 400, "invalid_body"),
        (
            json!({"option_ordinal": 1, "option_ordinals": [1]}),
            400,
            "invalid_body",
        ),
        (json!({"option_ordinals": [1, 4]}), 422, "option_not_found"),
        (json!({"option_ordinals": [1, 1]}), 422, "option_not_found"),
    ] {
        let refused = choose(body.clone()).await;
        assert_eq!(refused.status, status, "{body}");
        assert_eq!(refused.reason(), reason, "{body}");
    }
    for (picks, stored, label, names, other) in [
        (
            json!([3, 1]),
            json!([1, 3]),
            json!("가, 다"),
            "1. 가, 3. 다",
            json!([1]),
        ),
        (json!([]), json!([]), Value::Null, "모두 제외", json!([2])),
    ] {
        let first = choose(json!({"option_ordinals": picks})).await;
        assert_eq!(first.status, 201, "{}", first.body);
        let held = &first.body["selection"];
        assert_eq!((&held["ordinals"], &held["label"]), (&stored, &label));
        let again = choose(json!({"option_ordinals": stored})).await;
        assert_eq!(again.status, 200, "{}", again.body);
        let late = choose(json!({"option_ordinals": other})).await;
        assert_eq!(
            (late.status.as_u16(), late.reason()),
            (409, "already_selected")
        );
        assert_eq!(&late.body["context"]["selection"], held);
        let pending = store::pending(&rig.pool, id).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].1.ends_with(&format!("선택: {names}")));
        rig.sql("DELETE FROM decision_delivery_attempts").await;
        rig.sql("DELETE FROM decision_input_events").await;
    }
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_and_discord_selections_race_for_one_row_pg() {
    let rig = Rig::new().await;
    let app = rig.api(Some(OWNER));
    rig.start_bot();
    let id = rig.ask().await;
    rig.sweep().await;
    let select = format!("{INBOX}/{id}/selection");
    let pick = json!({"option_ordinal": 1});
    for headers in [vec![], vec![("x-agent-id", "asker")]] {
        let refused = http_with(&app, ("POST", &select), "", pick.clone(), &headers).await;
        assert_eq!(refused.status, 403);
        assert_eq!(refused.reason(), "user_session_required");
    }
    let token = rig.login(&app).await;
    let both = [("x-agent-id", "asker")];
    let both = http_with(&app, ("POST", &select), &token, pick.clone(), &both).await;
    assert_eq!(
        (both.status, both.reason()),
        (StatusCode::BAD_REQUEST, "actor_ambiguous")
    );
    let foreign = [("origin", "https://other")];
    let foreign = http_with(&app, ("POST", &select), &token, pick.clone(), &foreign).await;
    assert_eq!(
        (foreign.status, foreign.reason()),
        (StatusCode::FORBIDDEN, "origin_mismatch")
    );
    let extra = json!({"option_ordinal": 1, "actor": "someone"});
    let extra = http(&app, ("POST", &select), &token, extra).await;
    assert_eq!(
        (extra.status, extra.reason()),
        (StatusCode::BAD_REQUEST, "invalid_body")
    );
    for several in [json!([1, 2]), json!([])] {
        let several = json!({"option_ordinals": several});
        let several = http(&app, ("POST", &select), &token, several).await;
        assert_eq!(several.status, 422);
        assert_eq!(several.reason(), "option_not_found");
    }
    let missing = format!("{INBOX}/{}/selection", Uuid::new_v4());
    let missing = http(&app, ("POST", &missing), &token, pick.clone()).await;
    assert_eq!(
        (missing.status, missing.reason()),
        (StatusCode::NOT_FOUND, "decision_not_found")
    );
    assert_eq!(
        rig.count("SELECT COUNT(*) FROM decision_input_events")
            .await,
        0
    );

    let request = rig.read(id).await;
    let clicked = click(&request, OWNER, &request.button_handles[1], 800);
    let (web, discord) = tokio::join!(
        http(&app, ("POST", &select), &token, pick.clone()),
        discussion::select(&clicked, &rig.shared)
    );
    let discord_won = discord.unwrap() == discussion::Selection::Recorded;
    assert_eq!(
        web.status,
        if discord_won { 409 } else { 201 },
        "{}",
        web.body
    );
    let selections = "SELECT COUNT(*) FROM decision_input_events WHERE kind = 'selection'";
    assert_eq!(rig.count(selections).await, 1);
    let detail = http(&app, ("GET", &format!("{INBOX}/{id}")), "", Value::Null).await;
    let first = &detail.body["decision"]["selection"];
    let (source, ordinal) = if discord_won {
        ("discord", 2)
    } else {
        ("dashboard", 1)
    };
    assert_eq!(
        (&first["source"], &first["ordinal"]),
        (&json!(source), &json!(ordinal))
    );
    assert_eq!(first["selected_by"], OWNER.to_string());
    assert_eq!(detail.body["decision"]["lifecycle"], "selecting");
    assert_eq!(
        detail.body["decision"]["not_selectable_reason"],
        "already_selected"
    );
    let loser = json!({"option_ordinal": 3 - ordinal});
    let loser = http(&app, ("POST", &select), &token, loser).await;
    assert_eq!(
        (loser.status, loser.reason()),
        (StatusCode::CONFLICT, "already_selected")
    );
    assert_eq!(&loser.body["context"]["selection"], first);
    let same = http(
        &app,
        ("POST", &select),
        &token,
        json!({"option_ordinal": ordinal}),
    )
    .await;
    assert_eq!(same.status, 200);
    assert_eq!(
        (&same.body["recorded"], &same.body["selection"]),
        (&json!(false), first)
    );
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_opinion_is_noticed_once_and_a_choice_closes_the_post_pg() {
    let rig = Rig::new().await;
    let app = rig.api(Some(OWNER));
    rig.start_bot();
    let token = rig.login(&app).await;
    let id = rig.ask().await;
    let select = format!("{INBOX}/{id}/selection");
    let opine = format!("{INBOX}/{id}/opinions");
    let pick = json!({"option_ordinal": 1});
    let early = http(&app, ("POST", &select), &token, pick.clone()).await;
    assert_eq!(
        (early.status, early.reason()),
        (StatusCode::CONFLICT, "decision_not_published")
    );
    rig.sweep().await;

    let mut said = json!({"text": "🙂".repeat(900), "idempotency_key": Uuid::new_v4()});
    let first = http(&app, ("POST", &opine), &token, said.clone()).await;
    assert_eq!(first.status, 201, "{}", first.body);
    let again = http(&app, ("POST", &opine), &token, said.clone()).await;
    assert_eq!(again.status, 200);
    assert_eq!(
        again.body,
        json!({"recorded": false, "event_id": first.body["event_id"]})
    );
    said["text"] = json!("다른 의견");
    let other = http(&app, ("POST", &opine), &token, said.clone()).await;
    assert_eq!(
        (other.status, other.reason()),
        (StatusCode::CONFLICT, "idempotency_conflict")
    );
    for text in ["", "a".repeat(1_801).as_str()] {
        said["text"] = json!(text);
        let refused = http(&app, ("POST", &opine), &token, said.clone()).await;
        assert_eq!(refused.status, 422);
        assert_eq!(refused.reason(), "opinion_length");
    }

    rig.deliver_pending(id).await;
    for _ in 0..2 {
        rig.sweep().await;
    }
    let sent = rig.drain().await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "200 OK", "{sent:?}");
    {
        let forum = rig.mock.lock().unwrap();
        assert!(forum.references.is_empty());
        let notice = &forum.messages.last().unwrap().2;
        assert!(notice.starts_with(OPINION_DELIVERED), "{notice}");
    }
    let settled = "SELECT COUNT(*) FROM decision_followups WHERE kind = 'notice'";
    assert_eq!(rig.count(settled).await, 1);

    worker::spawn(
        &rig.shared,
        rig.registry.clone(),
        bot_http::clients(&rig.registry).clone(),
    );
    let chosen = http(&app, ("POST", &select), &token, pick).await;
    assert_eq!(chosen.status, 201, "{}", chosen.body);
    poll_within(
        async || match rig.starter() {
            (_, disabled) if disabled == [true, true] => Ok(()),
            (text, _) => Err(text),
        },
        Duration::from_secs(20),
        "the Discord post to close its buttons",
    )
    .await
    .unwrap();
    rig.settle_as(id, "selection", "delivered").await;
    rig.sweep().await;
    rig.sweep().await;
    let bot = discord_mock::BOT_ID;
    let left = store::live_requests(&rig.pool, bot, bot).await.unwrap();
    assert!(left.is_empty(), "{left:?}");
    assert!(rig.mock.lock().unwrap().dm_cards.is_empty());
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_inbox_revalidates_pages_and_never_shows_requester_secrets_pg() {
    let rig = Rig::new().await;
    let app = rig.api(Some(OWNER));
    let mut listener = sqlx::postgres::PgListener::connect_with(&rig.pool)
        .await
        .unwrap();
    listener.listen("adk_dashboard").await.unwrap();
    let id = rig.ask_with(json!({"record_only": true})).await;
    let created = await_within(listener.recv(), WAIT_CAP).await.unwrap();
    let created: Value = serde_json::from_str(created.payload()).unwrap();
    assert_eq!(
        created,
        json!({"topic": "decision", "id": id, "project_id": null, "op": "created",
               "revision": null, "hint": null})
    );
    rig.sweep().await;
    let detail = format!("{INBOX}/{id}");
    let handles = rig.read(id).await.button_handles;
    let mut tags = Vec::new();
    for path in [INBOX, detail.as_str()] {
        let read = http(&app, ("GET", path), "", Value::Null).await;
        assert_eq!(read.status, 200, "{}", read.body);
        assert_eq!(read.headers["cache-control"], "private, no-cache");
        for secret in ["capability", "button_handles", CAPABILITY, &handles[0]] {
            assert!(!read.body.to_string().contains(secret), "{secret}");
        }
        tags.push((path, read.headers["etag"].to_str().unwrap().to_string()));
    }

    rig.sql("NOTIFY adk_dashboard, 'published'").await;
    while await_within(listener.recv(), WAIT_CAP)
        .await
        .unwrap()
        .payload()
        != "published"
    {}
    store::scanned(&rig.pool, id, None).await.unwrap();
    rig.sql("NOTIFY adk_dashboard, 'scanned'").await;
    let next = await_within(listener.recv(), WAIT_CAP).await.unwrap();
    assert_eq!(next.payload(), "scanned", "a scan is not a change");
    for (path, tag) in &tags {
        let known = [("if-none-match", tag.as_str())];
        let again = http_with(&app, ("GET", path), "", Value::Null, &known).await;
        assert_eq!(again.status, 304, "{path}");
    }

    rig.says(OWNER, "의견 하나");
    rig.says(OWNER, "2번");
    rig.sweep().await;
    let shown = http(&app, ("GET", &detail), "", Value::Null).await;
    let decision = &shown.body["decision"];
    assert_eq!(decision["lifecycle"], "closed");
    assert_eq!(decision["selection"]["source"], "discord");
    assert_eq!(decision["selection"]["label"], "축소");
    assert_eq!(decision["opinions"][0]["text"], "의견 하나");
    assert_eq!(decision["discord"]["publication"], "published");
    let url = format!("https://discord.com/channels/{GUILD}/800");
    assert_eq!(decision["discord"]["thread_url"], url);

    let newer = rig.ask_with(json!({"ref": "r2"})).await;
    let page = |query: String| http_owned(&app, format!("{INBOX}?{query}"));
    let first = page("status=all&limit=1".into()).await;
    assert_eq!(first.body["open_count"], 1);
    assert_eq!(first.body["decisions"][0]["request_id"], newer.to_string());
    let cursor = first.body["next_cursor"].as_str().unwrap();
    let second = page(format!("status=all&limit=1&cursor={cursor}")).await;
    assert_eq!(second.body["decisions"][0]["request_id"], id.to_string());
    assert!(second.body["next_cursor"].is_null());
    for (query, reason) in [
        (format!("status=closed&cursor={cursor}"), "invalid_cursor"),
        ("cursor=broken".into(), "invalid_cursor"),
        ("limit=201".into(), "invalid_query"),
    ] {
        let refused = page(query).await;
        assert_eq!((refused.status.as_u16(), refused.reason()), (400, reason));
    }
    drop(listener);
    rig.close().await;
}

async fn http_owned(app: &Router, path: String) -> Reply {
    http(app, ("GET", &path), "", Value::Null).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_member_connects_by_own_dm_and_only_the_owner_manages_users_pg() {
    const USERS: &str = "/users";
    let rig = Rig::new().await;
    let app = rig.api(Some(OWNER));
    rig.start_bot();
    let owner = rig.login(&app).await;
    let person = |name: &str, id: u64| json!({"name": name, "color": "#404040", "discord_user_id": id.to_string()});
    let create = async |cookie: &str, body: Value| http(&app, ("POST", USERS), cookie, body).await;
    let unowned = create("", person("동료", STRANGER)).await;
    assert_eq!(
        (unowned.status.as_u16(), unowned.reason()),
        (403, "user_session_required")
    );
    let foreign = [("origin", "https://other")];
    let body = person("동료", STRANGER);
    let foreign = http_with(&app, ("POST", USERS), &owner, body, &foreign).await;
    assert_eq!(foreign.reason(), "origin_mismatch");
    let mut second_owner = person("동료", STRANGER);
    second_owner["role"] = json!("owner");
    let mut colorless = person("동료", STRANGER);
    colorless["color"] = json!("red");
    for (body, status, reason) in [
        (second_owner, 400, "invalid_body"),
        (colorless, 422, "color_invalid"),
        (person(" ", STRANGER), 422, "name_invalid"),
        (person("동료", 0), 422, "discord_user_id_invalid"),
        (person("나", OWNER), 409, "discord_user_exists"),
    ] {
        let refused = create(&owner, body).await;
        assert_eq!(
            (refused.status.as_u16(), refused.reason()),
            (status, reason)
        );
    }
    let added = create(&owner, person("동료", STRANGER)).await;
    assert_eq!(added.status, 201, "{}", added.body);
    let member = added.body["user"].clone();
    assert_eq!(member["role"], "member");
    let owner_path = format!("{USERS}/u_owner");
    let member_path = format!("{USERS}/{}", member["id"].as_str().unwrap());

    let patch = async |path: &str, body: Value| http(&app, ("PATCH", path), &owner, body).await;
    for (path, role) in [(&*owner_path, "member"), (&*member_path, "owner")] {
        let refused = patch(path, json!({"expected_revision": 1, "role": role})).await;
        assert_eq!(
            (refused.status.as_u16(), refused.reason()),
            (400, "invalid_body")
        );
    }
    let renamed = patch(
        &member_path,
        json!({"expected_revision": 1, "name": "새 이름"}),
    )
    .await;
    assert_eq!(renamed.body["user"]["revision"], 2, "{}", renamed.body);
    let late = patch(
        &member_path,
        json!({"expected_revision": 1, "name": "늦음"}),
    )
    .await;
    assert_eq!(
        (late.status.as_u16(), late.reason()),
        (409, "user_revision_conflict")
    );
    assert_eq!(late.body["context"]["current_revision"], 2);

    let nobody = json!({"user_id": "u_nobody"});
    let nobody = http(&app, ("POST", PAIRINGS), "", nobody).await;
    assert_eq!(
        (nobody.status.as_u16(), nobody.reason()),
        (404, "user_not_found")
    );
    let asked = http(
        &app,
        ("POST", PAIRINGS),
        "",
        json!({"user_id": member["id"]}),
    )
    .await;
    assert_eq!(asked.status, 201, "{}", asked.body);
    let id = asked.body["pairing"]["pairing_id"].clone();
    let opened = Opened {
        path: format!("{PAIRINGS}/{}", id.as_str().unwrap()),
        id,
        cookie: asked.issued("adk_pairing"),
    };
    assert_eq!(rig.dm_settled(&app, &opened).await["dm_state"], "sent");
    let recipients = rig.mock.lock().unwrap().dm_recipients.clone();
    assert_eq!(recipients, [OWNER.to_string(), STRANGER.to_string()]);
    let proof = json!({"pairing_id": opened.id});
    let [approve, _] = rig.buttons();
    rig.press(&approve, OWNER, false).await;
    let early = http(&app, ("POST", SESSION), &opened.cookie, proof.clone()).await;
    assert_eq!(early.reason(), "pairing_pending");
    rig.press(&approve, STRANGER, false).await;
    let session = http(&app, ("POST", SESSION), &opened.cookie, proof).await;
    assert_eq!(session.status, 200, "{}", session.body);
    let session = session.issued("adk_user_session");
    let shown = http(&app, ("GET", SESSION), &session, Value::Null).await;
    assert_eq!(shown.body["user"]["id"], member["id"]);
    let refused = create(&session, person("셋째", 102)).await;
    assert_eq!(
        (refused.status.as_u16(), refused.reason()),
        (403, "owner_required")
    );

    rig.allow(&[STRANGER]).await;
    let mut events = sqlx::postgres::PgListener::connect_with(&rig.pool)
        .await
        .unwrap();
    events.listen("adk_dashboard").await.unwrap();
    let direct = json!({"recipient":{"dm_only":STRANGER.to_string()}});
    let (posted, body) = rig.post_ask(direct).await;
    assert_eq!(posted, 201, "{body}");
    assert!(body.get("chat_reply").is_none() && body.get("dm_error").is_none());
    let id = body["request_id"].as_str().unwrap();
    let changed = await_within(events.recv(), WAIT_CAP).await.unwrap();
    let change: Value = serde_json::from_str(changed.payload()).unwrap();
    assert_eq!(change["topic"], "decision");
    assert_eq!(change["id"], "private");
    drop(events);
    let detail = format!("{INBOX}/{id}");
    let select = format!("{detail}/selection");
    for cookie in ["", owner.as_str()] {
        let list = http(&app, ("GET", INBOX), cookie, Value::Null).await;
        assert_eq!(list.body["open_count"], 0);
        assert_eq!(list.body["decisions"], json!([]));
        let hidden = http(&app, ("GET", &detail), cookie, Value::Null).await;
        assert_eq!(hidden.status, 404);
    }
    let pick = json!({"option_ordinal":2});
    assert_eq!(
        http(&app, ("POST", &select), &owner, pick.clone())
            .await
            .status,
        404
    );
    let mine = http(&app, ("GET", INBOX), &session, Value::Null).await;
    assert_eq!(mine.body["open_count"], 1);
    assert_eq!(mine.body["decisions"][0]["request_id"], id);
    let read = http(&app, ("GET", &detail), &session, Value::Null).await;
    assert_eq!(read.status, 200);
    assert_eq!(
        read.body["decision"]["discord"]["thread_url"],
        "https://discord.com/channels/@me/909/9001"
    );
    let chosen = http(&app, ("POST", &select), &session, pick).await;
    assert_eq!(chosen.status, 201, "{}", chosen.body);
    rig.run_worker().await;
    assert_eq!(rig.mock.lock().unwrap().posts, 0);
    assert!(
        rig.mock
            .lock()
            .unwrap()
            .dm_edits
            .last()
            .unwrap()
            .to_string()
            .contains("축소")
    );
    {
        use crate::services::routines::{
            RoutineScriptLoader,
            store::{NewRoutine, RoutineStore},
            test_support::run_due_tick,
        };
        let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
            Arc::new(rig.pool.clone()),
            "Asia/Seoul",
            256 * 1024,
        );
        let temp = tempfile::tempdir().unwrap();
        let loader = RoutineScriptLoader::new().unwrap();
        let source = r#"agentdesk.routines.register({
          name: "Private decision",
          tick(ctx) {
            if (ctx.trigger?.source === "decision") {
              return { action: "complete", result: { option:ctx.trigger.option_key } };
            }
            return { action:"pause", decision: {
              title:"Private routine question", context:"fixture",
              options:[{label:"Continue",key:"continue"},{label:"Stop",key:"reject"}],
              expiresAt:new Date(Date.parse(ctx.now)+3600000).toISOString(),
              recipient:{dm_only:"owner"}
            }};
          }
        });"#;
        let attach = async |name: &str, private: bool| {
            let path = temp.path().join(format!("{name}.js"));
            let script = if private {
                source.to_owned()
            } else {
                source.replace(r#"recipient:{dm_only:"owner"}"#, "")
            };
            std::fs::write(&path, script).unwrap();
            let script_ref = loader.load_script(temp.path(), &path).unwrap();
            store
                .attach_routine(NewRoutine {
                    name: name.into(),
                    agent_id: Some("asker".into()),
                    script_ref: Some(script_ref),
                    next_due_at: Some(chrono::Utc::now() - chrono::Duration::minutes(1)),
                    execution_strategy: "persistent".into(),
                    max_retries: Some(0),
                    description: None,
                    fallback_agent_id: None,
                    status: None,
                    is_test: false,
                    post_prompt: None,
                    source_message_url: None,
                    schedule: None,
                    checkpoint: None,
                    discord_thread_id: None,
                    timeout_secs: None,
                })
                .await
                .unwrap();
        };
        attach("private-decision", true).await;
        let tick = || async {
            run_due_tick(&store, &loader, Some(rig.registry.as_ref()), None, 1, false)
                .await
                .unwrap()
                .1
        };
        let paused = tick().await;
        assert_eq!(paused.len(), 1);
        assert_eq!(paused[0].status, "paused", "{paused:?}");
        let request: Uuid =
            sqlx::query_scalar("SELECT decision_request_id FROM routine_runs WHERE id=$1")
                .bind(&paused[0].run_id)
                .fetch_one(&rig.pool)
                .await
                .unwrap();
        let before = rig.mock.lock().unwrap().dm_cards.len();
        rig.run_worker().await;
        rig.run_worker().await;
        {
            let mock = rig.mock.lock().unwrap();
            assert_eq!(mock.posts, 0);
            assert_eq!(mock.dm_cards.len(), before + 1);
            let heading =
                &mock.dm_cards.last().unwrap()["components"][0]["components"][0]["content"];
            assert!(
                heading
                    .as_str()
                    .unwrap()
                    .lines()
                    .nth(1)
                    .unwrap()
                    .starts_with("**")
            );
            assert_eq!(
                mock.dm_cards.last().unwrap()["allowed_mentions"]["users"],
                json!([])
            );
            assert_eq!(mock.dm_recipients.last().unwrap(), &OWNER.to_string());
        }
        let card = rig.dm(request).await;
        assert_eq!(card.scope, "dm");
        assert!(card.record_only && card.publication.forum_thread_id.is_none());
        let detail = format!("{INBOX}/{request}");
        let selection = format!("{detail}/selection");
        for cookie in ["", session.as_str()] {
            let list = http(&app, ("GET", INBOX), cookie, Value::Null).await;
            assert!(
                !list.body["decisions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["request_id"] == request.to_string())
            );
            assert_eq!(
                http(&app, ("GET", &detail), cookie, Value::Null)
                    .await
                    .status,
                404
            );
        }
        let read = http(&app, ("GET", &detail), &owner, Value::Null).await;
        assert_eq!(read.status, 200);
        assert_eq!(
            http(
                &app,
                ("POST", &selection),
                &owner,
                json!({"option_ordinal":1})
            )
            .await
            .status,
            201
        );
        assert_ne!(
            http(
                &app,
                ("POST", &selection),
                &owner,
                json!({"option_ordinal":2})
            )
            .await
            .status,
            201
        );
        rig.run_worker().await;
        assert_eq!(store.settle_decision_waits().await.unwrap(), 1);
        let runs = format!("/routines/{}/runs", paused[0].routine_id);
        for cookie in ["", session.as_str()] {
            let shown = http(&app, ("GET", &runs), cookie, Value::Null).await;
            assert_eq!(shown.status, 200, "{}", shown.body);
            let history = shown.body.to_string();
            assert!(history.contains(&request.to_string()), "{history}");
            assert!(
                !history.contains("Continue") && !history.contains("continue"),
                "{history}"
            );
        }
        let resumed = tick().await;
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].status, "succeeded", "{resumed:?}");
        assert_eq!(
            resumed[0].result_json.as_ref().unwrap()["option"],
            "continue"
        );
        assert_eq!(store.settle_decision_waits().await.unwrap(), 0);
        assert!(tick().await.is_empty());

        attach("default-decision", false).await;
        let default = tick().await;
        assert_eq!(default.len(), 1);
        assert_eq!(default[0].status, "paused");
        let before = rig.mock.lock().unwrap().dm_cards.len();
        rig.run_worker().await;
        rig.run_worker().await;
        {
            let mock = rig.mock.lock().unwrap();
            assert_eq!(mock.posts, 1);
            assert_eq!(mock.dm_cards.len(), before);
        }
        attach("refused-decision", true).await;
        let refused = tick().await;
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].status, "paused");
        rig.mock.lock().unwrap().refuse_dm = true;
        rig.run_worker().await;
        rig.run_worker().await;
        {
            let mut mock = rig.mock.lock().unwrap();
            assert_eq!(mock.posts, 1);
            assert_eq!(mock.dm_cards.len(), before);
            mock.refuse_dm = false;
        }
        assert_eq!(store.settle_decision_waits().await.unwrap(), 1);
        let (status, reason): (String, String) =
            sqlx::query_as("SELECT status,result_json->>'reason' FROM routine_runs WHERE id=$1")
                .bind(&refused[0].run_id)
                .fetch_one(&rig.pool)
                .await
                .unwrap();
        assert_eq!(
            (status.as_str(), reason.as_str()),
            ("skipped", "decision_post_failed")
        );
        assert_eq!(store.settle_decision_waits().await.unwrap(), 0);
        assert!(tick().await.is_empty());
    }
    let moved = rig.api(Some(STRANGER));
    let paired = http(&moved, ("POST", PAIRINGS), "", json!({})).await;
    assert_eq!(paired.status, 201, "{}", paired.body);
    let listed = http(&moved, ("GET", USERS), "", Value::Null).await;
    let listed = listed.body["users"].as_array().unwrap().clone();
    let shape = |user: &Value| {
        json!([
            user["id"],
            user["role"],
            user["name"],
            user["discord_user_id"]
        ])
    };
    assert_eq!(
        listed.iter().map(shape).collect::<Vec<_>>(),
        [
            json!(["u_owner", "owner", "새 이름", STRANGER.to_string()]),
            json!([member["id"], "member", "소유자", OWNER.to_string()]),
        ]
    );
    let ended = http(&moved, ("GET", SESSION), &session, Value::Null).await;
    assert_eq!(ended.body["authenticated"], false);
    rig.close().await;
}

impl Rig {
    async fn dm(&self, id: Uuid) -> RequestRow {
        requests::load_place(&self.pool, id, "dm")
            .await
            .unwrap()
            .unwrap()
    }

    fn both_show(&self, text: &str) {
        let mock = self.mock.lock().unwrap();
        for card in [&mock.starter, mock.dm_edits.last().unwrap()] {
            assert!(card.to_string().contains(text), "{text} {card}");
            assert!(Self::card_controls(card).is_empty());
            for part in card["components"][0]["components"].as_array().unwrap() {
                if part["type"] == 9 {
                    assert_eq!(part["accessory"]["disabled"], true);
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_rolling_workers_recover_dm_and_deliver_only_the_first_pick_pg() {
    let rig = Rig::new().await;
    rig.mock.lock().unwrap().lose_dm = true;
    let id = rig.legacy_both(json!({})).await;
    let old = sqlx::query(
        "INSERT INTO decision_publications
        (request_id,forum_id,provider_bot_id,provider_application_id)
        VALUES ($1,'711','12','13') ON CONFLICT (request_id) DO NOTHING",
    )
    .bind(id)
    .execute(&rig.pool)
    .await
    .unwrap_err();
    assert_eq!(
        old.as_database_error().unwrap().code().as_deref(),
        Some("42P10")
    );
    tokio::join!(rig.run_worker(), rig.run_worker());
    let forum = rig.read(id).await;
    let dm = rig.dm(id).await;
    assert_eq!(dm.dm_message_id.as_deref(), Some("9001"));
    assert_ne!(dm.button_handles, forum.button_handles);
    for fake in [
        click(&dm, STRANGER, &dm.button_handles[0], 9001),
        click(&dm, OWNER, &forum.button_handles[0], 9001),
        click(&dm, OWNER, &dm.button_handles[0], 9000),
    ] {
        assert_eq!(
            discussion::select(&fake, &rig.shared).await.unwrap(),
            discussion::Selection::Refused
        );
    }
    let mut direct = click(&dm, OWNER, &dm.button_handles[0], 9001);
    direct.id = serenity::InteractionId::new(9002);
    let public = click(&forum, OWNER, &forum.button_handles[1], 800);
    let (a, b) = tokio::join!(
        discussion::select(&direct, &rig.shared),
        discussion::select(&public, &rig.shared)
    );
    use discussion::Selection::{Previous, Recorded};
    let label = match (a.unwrap(), b.unwrap()) {
        (Recorded, Previous(held)) if held == "1번 「진행」" => "진행",
        (Previous(held), Recorded) if held == "2번 「축소」" => "축소",
        other => panic!("{other:?}"),
    };
    let deliveries = rig
        .registry
        .decision_deliveries
        .get_or_init(Default::default);
    tokio::join!(rig.run_worker(), rig.run_worker());
    assert_eq!(
        rig.count("SELECT COUNT(*) FROM decision_input_events WHERE kind='selection'")
            .await,
        1
    );
    assert_eq!(deliveries.lock().unwrap().len(), 1);
    assert!(deliveries.lock().unwrap()[0].contains(label));
    {
        let mock = rig.mock.lock().unwrap();
        assert_eq!((mock.posts, mock.dm_cards.len()), (1, 1));
        assert_eq!(mock.dm_recipients, [OWNER.to_string()]);
    }
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_dm_multi_pick_reaches_forum_and_inbox_then_result_pg() {
    let rig = Rig::new().await;
    let app = rig.api(Some(OWNER));
    let id = rig
        .legacy_both(
            json!({"multiple":true,"options":[{"label":"가"},{"label":"나"},{"label":"다"}]}),
        )
        .await;
    rig.run_worker().await;
    let dm = rig.dm(id).await;
    assert_eq!(dm.publication.publication, PublicationState::Disabled);
    let answered = serde_json::to_value(&dm.publication).unwrap();
    for field in ["publication", "dm_state", "forum_state"] {
        assert_eq!(answered[field], "published", "{field}");
    }
    assert_eq!(dm.dm_message_id.as_deref(), Some("9001"));
    let controls = Rig::card_controls(rig.mock.lock().unwrap().dm_edits.last().unwrap());
    let press = |n: usize| click(&dm, OWNER, controls[n]["custom_id"].as_str().unwrap(), 9001);
    let mut select = press(0);
    select.data.kind = serenity::ComponentInteractionDataKind::StringSelect {
        values: vec!["1".into(), "3".into()],
    };
    assert!(discussion::owned(&select, &rig.shared).await);
    let gateway = async |c| {
        rig.gateway(serenity::FullEvent::InteractionCreate {
            interaction: serenity::Interaction::Component(c),
        })
        .await
    };
    gateway(select).await;
    assert_eq!(rig.dm(id).await.draft, vec![1, 3]);
    assert!(rig.read(id).await.draft.is_empty());
    assert!(store::pending(&rig.pool, id).await.unwrap().is_empty());
    let mut confirm = press(1);
    confirm.id = serenity::InteractionId::new(9002);
    gateway(confirm).await;
    assert!(!store::draft(&rig.pool, &dm, &[2]).await.unwrap());
    assert_eq!(
        discussion::select(&press(1), &rig.shared).await.unwrap(),
        discussion::Selection::Previous("1. 가, 3. 다".into())
    );
    rig.deliver_pending(id).await;
    let path = format!("{INBOX}/{id}");
    let shown = http(&app, ("GET", &path), "", Value::Null).await;
    assert_eq!(
        shown.body["decision"]["selection"]["ordinals"],
        json!([1, 3])
    );
    rig.run_worker().await;
    rig.both_show("1. 가, 3. 다");
    assert!(
        followup::result(&rig.pool, (id, CAPABILITY), "두 항목 반영")
            .await
            .unwrap()
    );
    rig.run_worker().await;
    rig.both_show("두 항목 반영");
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_forum_and_http_picks_refresh_dm_and_reject_late_input_pg() {
    for web in [false, true] {
        let rig = Rig::new().await;
        let app = rig.api(Some(OWNER));
        let id = rig.legacy_both(json!({})).await;
        rig.run_worker().await;
        let detail = format!("{INBOX}/{id}");
        let before = http(&app, ("GET", &detail), "", Value::Null).await;
        assert!(before.body["decision"]["selection"].is_null());
        let mut events = sqlx::postgres::PgListener::connect_with(&rig.pool)
            .await
            .unwrap();
        events.listen("adk_dashboard").await.unwrap();
        if web {
            rig.start_bot();
            let cookie = rig.login(&app).await;
            let path = format!("{detail}/selection");
            let answer = http(&app, ("POST", &path), &cookie, json!({"option_ordinal":1})).await;
            assert_eq!(answer.status, 201, "{}", answer.body);
        } else {
            let open = rig.read(id).await;
            let button = click(&open, OWNER, &open.button_handles[0], 800);
            assert_eq!(
                discussion::select(&button, &rig.shared).await.unwrap(),
                discussion::Selection::Recorded
            );
        }
        let changed = loop {
            let notice = await_within(events.recv(), WAIT_CAP).await.unwrap();
            let notice: Value = serde_json::from_str(notice.payload()).unwrap();
            if notice["topic"] == "decision" {
                break notice;
            }
        };
        assert_eq!(
            (&changed["id"], &changed["op"]),
            (&json!(id), &json!("updated"))
        );
        drop(events);
        let after = http(&app, ("GET", &detail), "", Value::Null).await;
        assert_eq!(after.body["decision"]["selection"]["label"], "진행");
        rig.run_worker().await;
        rig.both_show("선택: ");
        let dm = rig.dm(id).await;
        let late = click(&dm, OWNER, &dm.button_handles[1], 9001);
        assert_eq!(
            discussion::select(&late, &rig.shared).await.unwrap(),
            discussion::Selection::Previous("1번 「진행」".into())
        );
        rig.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_recorded_pick_is_delivered_after_its_recipient_is_delisted_pg() {
    let rig = Rig::new().await;
    rig.allow(&[RECIPIENT]).await;
    let id = rig
        .legacy_both(json!({"recipient": RECIPIENT.to_string()}))
        .await;
    rig.run_worker().await;
    let dm = rig.dm(id).await;
    let pick = click(&dm, RECIPIENT, &dm.button_handles[0], 9001);
    assert_eq!(
        discussion::select(&pick, &rig.shared).await.unwrap(),
        discussion::Selection::Recorded
    );
    rig.allow(&[]).await;
    let deliveries = rig
        .registry
        .decision_deliveries
        .get_or_init(Default::default);
    rig.run_worker().await;
    assert_eq!(deliveries.lock().unwrap().len(), 1);
    for user in [RECIPIENT, OWNER] {
        let late = click(&dm, user, &dm.button_handles[1], 9001);
        assert_eq!(
            discussion::select(&late, &rig.shared).await.unwrap(),
            discussion::Selection::Refused
        );
    }
    rig.settle_as(id, "selection", "delivered").await;
    followup::result(&rig.pool, (id, CAPABILITY), "처리 완료")
        .await
        .unwrap();
    rig.run_worker().await;
    rig.both_show("처리 완료");
    assert!(rig.mock.lock().unwrap().locked);
    assert!(
        rig.drain()
            .await
            .iter()
            .any(|(status, _)| status == "200 OK")
    );
    assert_eq!(deliveries.lock().unwrap().len(), 1);
    assert_eq!(
        rig.mock.lock().unwrap().dm_recipients,
        [RECIPIENT.to_string()]
    );
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_delisted_before_post_never_redirects_a_dm_pg() {
    let rig = Rig::new().await;
    rig.allow(&[RECIPIENT]).await;
    let private = rig
        .ask_with(json!({"ref":"r2","recipient":{"dm_only":RECIPIENT.to_string()}}))
        .await;
    rig.allow(&[]).await;
    let public = rig
        .legacy_both(json!({"recipient":RECIPIENT.to_string()}))
        .await;
    rig.run_worker().await;
    for id in [public, private] {
        assert_eq!(
            rig.dm(id).await.publication.dm_error.as_deref(),
            Some("decision_dm_forbidden")
        );
    }
    assert!(rig.mock.lock().unwrap().dm_recipients.is_empty());
    assert_eq!(rig.mock.lock().unwrap().posts, 1);
    assert!(
        rig.read(private)
            .await
            .publication
            .forum_thread_id
            .is_none()
    );
    assert!(rig.starter().0.contains("<@100>"));
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_forum_edit_failure_does_not_block_history_or_reminder_pg() {
    let rig = Rig::new().await;
    let id = rig.ask().await;
    rig.mock.lock().unwrap().refuse_edit = true;
    rig.run_worker().await;
    assert!(rig.read(id).await.moderation_error.is_some());
    rig.age_publication().await;
    rig.sweep().await;
    assert_eq!(
        rig.count("SELECT COUNT(*) FROM decision_followups WHERE idempotency_key='unanswered-1'")
            .await,
        1
    );
    rig.says(OWNER, "놓친 의견");
    rig.sweep().await;
    assert_eq!(
        rig.count("SELECT COUNT(*) FROM decision_input_events WHERE kind='opinion'")
            .await,
        1
    );
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_close_during_delivery_refreshes_both_cards_after_settlement_pg() {
    let rig = Rig::new().await;
    let id = rig.legacy_both(json!({})).await;
    rig.run_worker().await;
    let dm = rig.dm(id).await;
    let pick = click(&dm, OWNER, &dm.button_handles[0], 9001);
    assert_eq!(
        discussion::select(&pick, &rig.shared).await.unwrap(),
        discussion::Selection::Recorded
    );
    let event = store::pending(&rig.pool, id).await.unwrap()[0].0;
    assert!(
        decisions::reserve_first_attempt(&rig.pool, event, "ticket")
            .await
            .unwrap()
    );
    assert!(decisions::begin_write(&rig.pool, event).await.unwrap());
    followup::close(&rig.pool, (id, CAPABILITY), "요청 종료")
        .await
        .unwrap();
    rig.run_worker().await;
    rig.both_show("요청 종료");
    rig.run_worker().await;
    assert_eq!(rig.mock.lock().unwrap().lock_requests, 1);
    rig.settle_as(id, "selection", "delivered").await;
    rig.run_worker().await;
    rig.both_show("세션에 전달됨");
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_cancel_and_expiry_close_both_cards_pg() {
    for expired in [true, false] {
        let rig = Rig::new().await;
        rig.allow(&[RECIPIENT]).await;
        let id = rig
            .legacy_both(json!({"recipient": RECIPIENT.to_string()}))
            .await;
        rig.run_worker().await;
        rig.allow(&[]).await;
        let expected = if expired {
            rig.sql("UPDATE decision_requests SET expires_at=NOW() WHERE closed_at IS NULL")
                .await;
            "기한 만료"
        } else {
            followup::close(&rig.pool, (id, CAPABILITY), "요청 취소")
                .await
                .unwrap();
            "요청 취소"
        };
        rig.run_worker().await;
        rig.both_show(expected);
        let app = rig.api(Some(OWNER));
        let detail = http_owned(&app, format!("{INBOX}/{id}")).await;
        assert_eq!(detail.status, 200, "{}", detail.body);
        let decision = &detail.body["decision"];
        assert_eq!(decision["request_id"], id.to_string());
        assert_eq!(decision["lifecycle"], "closed");
        assert_eq!(decision["conclusion"], expected);
        assert_eq!(decision["selectable"], false);
        assert!(decision["selection"].is_null());
        for card in [rig.read(id).await, rig.dm(id).await] {
            assert_eq!(card.lifecycle, Lifecycle::Closed);
            assert!(card.moderated_at.is_some());
        }
        rig.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_dm_failure_never_redirects_and_does_not_hide_forum_success_pg() {
    let rig = Rig::new().await;
    let (status, _) = rig
        .post_ask(json!({"recipient":{"dm_only":STRANGER.to_string()}}))
        .await;
    assert_eq!(status, 403);
    assert_eq!(rig.count("SELECT COUNT(*) FROM decision_requests").await, 0);
    assert!(rig.mock.lock().unwrap().dm_recipients.is_empty());
    rig.mock.lock().unwrap().refuse_dm = true;
    let (status, failed) = rig.post_ask(json!({"recipient":{"dm_only":"owner"}})).await;
    assert_eq!(status, 502, "{failed}");
    assert_eq!(failed["dm_error"], "decision_dm_forbidden");
    rig.run_worker().await;
    assert_eq!(rig.mock.lock().unwrap().posts, 0);
    assert_eq!(
        rig.count("SELECT COUNT(*) FROM decision_publications WHERE place='forum'")
            .await,
        0
    );
    let id = rig.legacy_both(json!({"ref":"another"})).await;
    rig.run_worker().await;
    let both = rig.read(id).await.publication;
    assert_eq!(both.dm_error.as_deref(), Some("decision_dm_forbidden"));
    assert_eq!(both.forum_thread_id.as_deref(), Some("800"));
    rig.close().await;

    let rig = Rig::new().await;
    let historical = rig.ask().await;
    sqlx::query("UPDATE decision_requests SET scope='both' WHERE request_id=$1")
        .bind(historical)
        .execute(&rig.pool)
        .await
        .unwrap();
    rig.run_worker().await;
    assert_eq!(rig.mock.lock().unwrap().posts, 0);
    assert!(rig.mock.lock().unwrap().dm_recipients.is_empty());
    assert!(
        !requests::claim(&rig.pool, historical, Some(FORUM), None, (12, 13), &[])
            .await
            .unwrap()
    );
    assert!(
        !requests::claim(&rig.pool, historical, None, Some(DM), (12, 13), &[])
            .await
            .unwrap()
    );
    followup::close(&rig.pool, (historical, CAPABILITY), "요청 취소")
        .await
        .unwrap();
    rig.run_worker().await;
    assert_eq!(rig.read(historical).await.lifecycle, Lifecycle::Closed);
    assert_eq!(
        rig.count("SELECT COUNT(*) FROM decision_publications")
            .await,
        0
    );
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_dm_survives_forum_deletion_without_reposting_pg() {
    let rig = Rig::new().await;
    let id = rig.legacy_both(json!({})).await;
    rig.run_worker().await;
    rig.mock.lock().unwrap().history_error = Some((StatusCode::NOT_FOUND, 10008));
    rig.sweep().await;
    let live = rig.read(id).await;
    assert_eq!(live.place, "dm");
    assert_eq!(live.lifecycle, Lifecycle::Open);
    assert!(live.publication.forum_thread_id.is_none());
    let other = rig
        .ask_with(json!({"ref":"r2","recipient":{"dm_only":OWNER.to_string()}}))
        .await;
    rig.run_worker().await;
    let second = rig.dm(other).await;
    let wrong = click(&second, OWNER, &live.button_handles[0], 9002);
    assert_eq!(
        discussion::select(&wrong, &rig.shared).await.unwrap(),
        discussion::Selection::Refused
    );
    let pick = click(&live, OWNER, &live.button_handles[1], 9001);
    assert_eq!(
        discussion::select(&pick, &rig.shared).await.unwrap(),
        discussion::Selection::Recorded
    );
    assert!(rig.dm(other).await.selected_option.is_none());
    assert!(
        followup::reply(&rig.pool, (id, CAPABILITY), None, "확인했어요")
            .await
            .unwrap()
    );
    let sent = rig.drain().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "200 OK");
    {
        let mock = rig.mock.lock().unwrap();
        assert_eq!((mock.posts, mock.dm_cards.len()), (1, 2));
        assert_eq!(
            mock.dm_replies[0]["message_reference"]["message_id"],
            "9001"
        );
    }
    rig.close().await;
}
