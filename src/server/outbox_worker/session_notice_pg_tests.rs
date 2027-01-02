use super::drain_message_outbox_once;
use crate::db::dispatch_test_db::DispatchPostgresTestDb;
use crate::domain::bot_role::UtilityBotRole;
use crate::services::chat::status::HealthRegistry;
use crate::services::message_outbox::{self, OutboxMessage};
use crate::services::turn_summary_line::NEW_CHAT_TITLE;
#[cfg(unix)]
use crate::services::turn_summary_line::{INTERRUPTED_MARK, INTERRUPTED_TITLE};
use poise::serenity_prelude::{Http, HttpBuilder};
use sqlx::{PgPool, Row};
use std::sync::{Arc, Mutex};

const CHANNEL: u64 = 72_280_700;
const TARGET: &str = "channel:72280700";
const SESSION: &str = "fixture-host:AgentDesk-claude-notify-inline-cc";
const ORIGINAL: &str = "♻️ 이전 대화 이어가기 실패\n사유: **new** reason\n복구: retained";
const REASON: &str = "lifecycle.session_resume_failed";
const NOTIFY: &str = "notify-inline-test-token";
const PROVIDER: &str = "provider-inline-test-token";

type Seen = Arc<Mutex<Vec<(String, String, serde_json::Value)>>>;

struct Isolation {
    _guards: [crate::config::TestEnvVarGuard; 2],
    _live: crate::config_live_reload::TestLiveGuard,
    _root: tempfile::TempDir,
}

impl Isolation {
    fn new() -> Self {
        let live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config.yaml");
        std::fs::write(&config, "server: {}\n").unwrap();
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let guards = [
            set("AGENTDESK_ROOT_DIR", root.path()),
            set("AGENTDESK_CONFIG", &config),
        ];
        crate::config_live_reload::install(crate::config::Config::default());
        Self {
            _guards: guards,
            _live: live,
            _root: root,
        }
    }
}

pub(crate) struct Discord {
    notify: Arc<Http>,
    provider: Arc<Http>,
    seen: Seen,
    blocked: Arc<std::sync::atomic::AtomicBool>,
    barred: Arc<std::sync::atomic::AtomicBool>,
    fates: Arc<Mutex<std::collections::VecDeque<&'static str>>>,
    task: tokio::task::AbortHandle,
}

impl Discord {
    pub(crate) async fn new() -> Self {
        Self::for_channels(&[CHANNEL]).await
    }

    pub(crate) async fn for_channels(channels: &[u64]) -> Self {
        use axum::body::Body;
        use axum::http::{Method, Request, StatusCode};
        use axum::response::IntoResponse;
        let channels = channels.to_vec();
        let seen = Seen::default();
        let recorded = seen.clone();
        let blocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let refusing = blocked.clone();
        let barred = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let barring = barred.clone();
        let fates: Arc<Mutex<std::collections::VecDeque<&'static str>>> = Arc::default();
        let (next, stored) = (fates.clone(), Arc::new(Mutex::new(Vec::new())));
        let app = axum::Router::new().fallback(move |request: Request<Body>| {
            let (recorded, next, stored) = (recorded.clone(), next.clone(), stored.clone());
            let refused = refusing.load(std::sync::atomic::Ordering::SeqCst);
            let barred = barring.load(std::sync::atomic::Ordering::SeqCst);
            let channel = request
                .uri()
                .path()
                .strip_prefix("/api/v10/channels/")
                .and_then(|rest| rest.split('/').next())
                .and_then(|id| id.parse::<u64>().ok())
                .filter(|id| channels.contains(id));
            async move {
                if refused {
                    return StatusCode::TOO_MANY_REQUESTS.into_response();
                }
                let method = request.method().clone();
                let path = request.uri().path().to_string();
                let authorization = request.headers().get("authorization")
                    .and_then(|value| value.to_str().ok()).unwrap_or_default().to_string();
                let body = axum::body::to_bytes(request.into_body(), 1024 * 1024).await.unwrap();
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
                recorded.lock().unwrap().push((method.to_string(), authorization.clone(), body.clone()));
                let me = serde_json::json!({
                    "id":"72280798", "username":"fixture", "discriminator":"0001", "avatar":null, "bot":true
                });
                if path == "/api/v10/users/@me" {
                    return axum::Json(me).into_response();
                }
                let Some(channel) = channel else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                let channel_path = format!("/api/v10/channels/{channel}");
                if barred && authorization.ends_with(PROVIDER) {
                    return StatusCode::FORBIDDEN.into_response();
                }
                if method == Method::GET && path == channel_path {
                    axum::Json(serde_json::json!({
                        "id": channel.to_string(), "type": 0, "name": "notify-inline-fixture",
                        "guild_id": "72280701", "position": 0, "permission_overwrites": [],
                        "nsfw": false, "parent_id": null
                    })).into_response()
                } else if method == Method::POST && path == format!("{channel_path}/messages") {
                    let fate = next.lock().unwrap().pop_front().unwrap_or_default();
                    let refusal = |status, text: &str| {
                        let body = serde_json::json!({"message":text,"code":0});
                        (status, axum::Json(body)).into_response()
                    };
                    match fate {
                        "refused" => return refusal(StatusCode::BAD_REQUEST, "refused"),
                        "forbidden" => return refusal(StatusCode::FORBIDDEN, "forbidden"),
                        "dropped" => return refusal(StatusCode::BAD_GATEWAY, "dropped"),
                        _ => {}
                    }
                    let mut kept = stored.lock().unwrap();
                    let id = channel + 99 + kept.len() as u64;
                    kept.insert(0, serde_json::json!({
                        "id": id.to_string(), "channel_id": channel.to_string(), "author": me,
                        "content": body["content"].as_str().unwrap_or_default(),
                        "components": body["components"].as_array().cloned().unwrap_or_default(), "nonce": body["nonce"],
                        "timestamp": chrono::Utc::now(), "edited_timestamp": null, "tts": false,
                        "mention_everyone": false, "mentions": [], "mention_roles": [],
                        "attachments": [], "embeds": [], "pinned": false, "type": 0
                    }));
                    if fate == "lost" {
                        return refusal(StatusCode::BAD_GATEWAY, "lost");
                    }
                    axum::Json(serde_json::json!({
                        "id": id.to_string(), "channel_id": channel.to_string(), "author": me,
                        "content": body["content"].as_str().unwrap_or_default(), "timestamp":"2026-10-23T00:00:00+00:00",
                        "edited_timestamp":null, "tts":false, "mention_everyone":false,
                        "mentions":[], "mention_roles":[], "attachments":[], "embeds":[], "pinned":false, "type":0
                    })).into_response()
                } else if method == Method::PATCH {
                    let mut kept = stored.lock().unwrap();
                    let at = kept.iter().position(|by: &serde_json::Value| {
                        path.ends_with(by["id"].as_str().unwrap())
                    });
                    let Some(at) = at else {
                        return StatusCode::NOT_FOUND.into_response();
                    };
                    if next.lock().unwrap().front() == Some(&"deleted") {
                        next.lock().unwrap().pop_front();
                        kept.remove(at);
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    kept[at]["components"] = body["components"].clone();
                    let mut edited = kept[at].clone();
                    edited["components"] = serde_json::json!([]);
                    axum::Json(edited).into_response()
                } else if method == Method::GET && path == format!("{channel_path}/messages") {
                    if next.lock().unwrap().front() == Some(&"unreadable") {
                        return StatusCode::FORBIDDEN.into_response();
                    }
                    axum::Json(stored.lock().unwrap().clone()).into_response()
                } else { StatusCode::NOT_FOUND.into_response() }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let build = |token| {
            Arc::new(
                HttpBuilder::new(token)
                    .proxy(proxy.clone())
                    .ratelimiter_disabled(true)
                    .build(),
            )
        };
        let (notify, provider) = (build(NOTIFY), build(PROVIDER));
        let task =
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }).abort_handle();
        Self {
            notify,
            provider,
            seen,
            blocked,
            barred,
            fates,
            task,
        }
    }

    pub(crate) fn posts(&self) -> Vec<(String, serde_json::Value)> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(method, ..)| method == "POST")
            .map(|(_, auth, body)| (auth.clone(), body.clone()))
            .collect()
    }

    pub(crate) async fn registry(&self) -> Arc<HealthRegistry> {
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        crate::services::chat::outbound::bot_http::clients(&registry)
            .set_utility_bot_http_for_tests(UtilityBotRole::Notify, self.notify.clone())
            .await;
        registry
    }
}

impl Drop for Discord {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn database(label: &str) -> (DispatchPostgresTestDb, Arc<PgPool>) {
    let db = DispatchPostgresTestDb::try_create("adk_outbox_inline", label)
        .await
        .expect("session notice contracts require real isolated PostgreSQL; never skip");
    let pool = Arc::new(db.connect_and_migrate().await);
    (db, pool)
}

async fn designation(pool: &PgPool, id: i64) -> Option<serde_json::Value> {
    sqlx::query_scalar("SELECT session_notice FROM message_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn assert_inline(content: &str) {
    assert!(
        content.starts_with("-# "),
        "designated session notice must use provider subtext, not the old header: {content:?}"
    );
    assert_eq!(
        content.lines().count(),
        1,
        "raw multiline must never escape the session notice display contract: {content:?}"
    );
    assert!(
        !content.chars().any(char::is_control),
        "session notice must strip control characters: {content:?}"
    );
    assert!(
        !content.contains(['\u{2028}', '\u{2029}']),
        "session notice must strip Unicode line separators"
    );
    assert!(
        !content.contains("**"),
        "session notice must escape header markdown: {content:?}"
    );
    assert!(content.encode_utf16().count() <= 2_000);
}

#[tokio::test]
async fn eligible_lifecycle_notice_pins_provider_display_and_deduplicates_after_restart_pg() {
    let _isolation = Isolation::new();
    let (db, pool) = database("enqueue-time provider display and restart sentinel").await;
    let discord = Discord::new().await;
    let registry = discord.registry().await;
    let _provider_rest = crate::services::chat::session_notice_delivery::register_test_provider(
        &registry,
        "claude",
        CHANNEL,
        discord.provider.clone(),
        pool.as_ref().clone(),
    )
    .await;
    let resolved = crate::services::chat::session_notice_delivery::channel_provider(
        &registry,
        crate::domain::ids::ChannelId::new(CHANNEL),
        None,
    )
    .await
    .expect("unhinted lookup must resolve the actual channel owner");
    assert_eq!(resolved.as_str(), "claude");
    assert!(
        crate::services::chat::session_notice_delivery::channel_provider(
            &registry,
            crate::domain::ids::ChannelId::new(CHANNEL + 1),
            None,
        )
        .await
        .is_err(),
        "one registered provider must not claim an unrelated unbound channel"
    );
    {
        let ambiguous = discord.registry().await;
        let _claude_rest = crate::services::chat::session_notice_delivery::register_test_provider(
            &ambiguous,
            "claude",
            CHANNEL,
            discord.provider.clone(),
            pool.as_ref().clone(),
        )
        .await;
        let _codex_rest = crate::services::chat::session_notice_delivery::register_test_provider(
            &ambiguous,
            "codex",
            CHANNEL,
            discord.provider.clone(),
            pool.as_ref().clone(),
        )
        .await;
        assert!(
            crate::services::chat::session_notice_delivery::channel_provider(
                &ambiguous,
                crate::domain::ids::ChannelId::new(CHANNEL),
                None,
            )
            .await
            .is_err(),
            "unhinted lookup must defer when two providers own the channel"
        );
    }
    assert!(
        message_outbox::enqueue_lifecycle_notification_pg(
            &pool,
            TARGET,
            Some(SESSION),
            REASON,
            ORIGINAL
        )
        .await
        .unwrap()
    );
    assert!(
        !message_outbox::enqueue_lifecycle_notification_pg(
            &pool,
            TARGET,
            Some(SESSION),
            REASON,
            ORIGINAL
        )
        .await
        .unwrap()
    );
    let row = sqlx::query("SELECT id,bot,content,dedupe_key FROM message_outbox")
        .fetch_one(pool.as_ref())
        .await
        .unwrap();
    let id: i64 = row.get("id");
    assert_eq!(
        row.get::<String, _>("bot"),
        "notify",
        "display metadata must not rewrite row bot/dedupe identity"
    );
    assert_eq!(row.get::<String, _>("content"), ORIGINAL);
    let dedupe: Option<String> = row.get("dedupe_key");
    assert!(dedupe.is_some());
    let display = designation(&pool, id)
        .await
        .expect("eligible producer must freeze display metadata when its row is created");
    assert_eq!(display["version"], 1);
    assert_eq!(display["provider_hint"], "claude");
    assert_inline(display["content"].as_str().unwrap());
    assert!(display["content"].as_str().unwrap().contains("(+2줄)"));
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "inline-first-worker").await,
        1
    );
    let posts = discord.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].0,
        format!("Bot {PROVIDER}"),
        "designated notice must post with the owning provider, never notify"
    );
    assert_eq!(posts[0].1["embeds"][0]["title"], NEW_CHAT_TITLE);
    assert_eq!(posts[0].1["embeds"][0]["description"], ORIGINAL);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap(),
        "sent"
    );
    let reopened = Arc::new(db.connect_and_migrate().await);
    assert!(
        !message_outbox::enqueue_lifecycle_notification_pg(
            &reopened,
            TARGET,
            Some(SESSION),
            REASON,
            ORIGINAL
        )
        .await
        .unwrap()
    );
    assert_eq!(
        drain_message_outbox_once(&reopened, &registry, "inline-restarted-worker").await,
        0
    );
    assert_eq!(
        discord.posts().len(),
        1,
        "a sent row survives normal pool/worker restart without another post"
    );
    assert_eq!(designation(&reopened, id).await, Some(display));
    let overflow = message_outbox::enqueue_outbox_pg_returning_id(
        &pool,
        OutboxMessage {
            target: TARGET,
            content: "⚠️ queue overflow",
            bot: "notify",
            source: "queue_overflow_notice",
            reason_code: Some("queue_overflow.evict"),
            session_key: Some(SESSION),
        },
    )
    .await
    .unwrap()
    .expect("overflow fixture must enqueue");
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "inline-overflow-worker").await,
        1
    );
    let posts = discord.posts();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[1].0, format!("Bot {NOTIFY}"));
    let content = posts[1].1["components"][0]["components"][0]["content"].as_str();
    let (visible, marked) =
        crate::domain::outbound::alert_origin::strip_operational_alert_origin(content.unwrap());
    assert!(marked, "overflow POST must retain its non-turn origin");
    assert!(visible.starts_with("`대기열 가득 참`\n⚠️ queue overflow"));
    assert_eq!(designation(&pool, overflow).await.unwrap()["by"], "notify");
    #[cfg(unix)]
    {
        crate::services::chat::outbound::bot_http::clients(&registry)
            .register_http("claude".into(), discord.provider.clone())
            .await;
        for _ in 0..2 {
            crate::services::chat::queue::retained_notice::provider_exit(
                &pool,
                "claude",
                CHANNEL,
                "interrupted",
                crate::services::turn_summary_line::INTERRUPTED_MARK,
            )
            .await
            .unwrap();
        }
        assert_eq!(
            drain_message_outbox_once(&pool, &registry, "exit-worker").await,
            1
        );
        let posts = discord.posts();
        assert_eq!(posts.len(), 3);
        assert_eq!(posts[2].0, format!("Bot {PROVIDER}"));
        let notice = &posts[2].1["embeds"][0];
        assert_eq!(notice["title"], INTERRUPTED_TITLE);
        assert!(
            notice["description"]
                .as_str()
                .unwrap()
                .contains(INTERRUPTED_MARK)
        );
    }
    reopened.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn designated_unknown_owner_retries_without_notify_fallback_pg() {
    let _isolation = Isolation::new();
    let (db, pool) = database("unknown provider display owner retries without notify").await;
    let discord = Discord::new().await;
    let registry = discord.registry().await;
    assert!(
        message_outbox::enqueue_lifecycle_notification_pg(
            &pool,
            TARGET,
            Some("unknown-owner-session"),
            REASON,
            ORIGINAL
        )
        .await
        .unwrap()
    );
    let id: i64 = sqlx::query_scalar("SELECT id FROM message_outbox")
        .fetch_one(pool.as_ref())
        .await
        .unwrap();
    let display = designation(&pool, id)
        .await
        .expect("eligible unknown-owner row must still retain its provider display designation");
    assert!(display["provider_hint"].is_null());
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "unknown-owner-worker").await,
        1
    );
    assert!(
        discord.posts().is_empty(),
        "unknown owner must not notify: the existing outbox retry owns delivery"
    );
    let row =
        sqlx::query("SELECT status,retry_count,sent_at,error FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
    assert_eq!(row.get::<String, _>("status"), "pending");
    assert_eq!(row.get::<i64, _>("retry_count"), 1);
    assert!(
        row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("sent_at")
            .is_none()
    );
    assert!(row.get::<Option<String>, _>("error").is_some());
    assert_eq!(designation(&pool, id).await, Some(display.clone()));
    let _provider_rest = crate::services::chat::session_notice_delivery::register_test_provider(
        &registry,
        "claude",
        CHANNEL,
        discord.provider.clone(),
        pool.as_ref().clone(),
    )
    .await;
    sqlx::query("UPDATE message_outbox SET next_attempt_at=NOW() WHERE id=$1")
        .bind(id)
        .execute(pool.as_ref())
        .await
        .unwrap();
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "late-owner-worker").await,
        1,
        "an unknown-owner notice must remain deliverable by the existing retry path"
    );
    let posts = discord.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].0,
        format!("Bot {PROVIDER}"),
        "a null hint must resolve the actual owner at retry, never the notify bot"
    );
    assert_eq!(posts[0].1["embeds"][0]["title"], NEW_CHAT_TITLE);
    assert_eq!(posts[0].1["embeds"][0]["description"], ORIGINAL);
    assert_eq!(
        designation(&pool, id).await,
        Some(display),
        "runtime owner resolution must not rewrite the enqueue-time designation"
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT status FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap(),
        "sent"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn outbox_commit_fans_out_and_reconnect_sweeps_without_polling_pg() {
    use super::{BUSY_RETRY, claim::next_wakeup_delay, wait_for_outbox_batch};
    use crate::services::chat::pg_wakeup::{FALLBACK, Topic, subscribe};
    use std::time::Duration;
    use tokio::time::{Instant, timeout};

    let _isolation = Isolation::new();
    let (db, pool) = database("outbox notification, quiescence and reconnect").await;
    let discord = Discord::new().await;
    let registry = discord.registry().await;
    let mut wake = subscribe(&pool, Topic::Outbox);
    let mut second = subscribe(&pool, Topic::Outbox);
    let mut routines = subscribe(&pool, Topic::RoutineDue);
    for subscribed in [&mut wake, &mut second, &mut routines] {
        timeout(Duration::from_secs(3), subscribed.changed())
            .await
            .expect("LISTEN registration sweeps every interested worker");
    }

    let listener_pids = || {
        let pool = Arc::clone(&pool);
        async move {
            sqlx::query_scalar::<_, i32>(
                "SELECT pid FROM pg_stat_activity
                 WHERE datname=current_database() AND application_name='agentdesk-pg-wakeup'",
            )
            .fetch_all(pool.as_ref())
            .await
            .unwrap()
        }
    };
    let pids = listener_pids().await;
    assert_eq!(
        pids.len(),
        1,
        "topic subscriptions share a single PG session"
    );
    let initial_pid = pids[0];

    let enqueue = OutboxMessage {
        target: TARGET,
        content: "transactional worker wake",
        bot: "notify",
        source: "system",
        reason_code: None,
        session_key: None,
    };
    assert_eq!(
        next_wakeup_delay(&pool, FALLBACK, BUSY_RETRY)
            .await
            .unwrap(),
        FALLBACK
    );
    let mut tx = pool.begin().await.unwrap();
    let first = message_outbox::enqueue_outbox_pg_on_tx_with_ttl(&mut tx, enqueue, 0)
        .await
        .unwrap()
        .unwrap();
    let deadline = Instant::now() + FALLBACK;
    assert!(
        timeout(
            Duration::from_millis(100),
            wait_for_outbox_batch(wake.changed(), deadline)
        )
        .await
        .is_err(),
        "the worker remains asleep until the enqueue transaction commits"
    );
    tx.commit().await.unwrap();
    timeout(Duration::from_secs(1), async {
        wait_for_outbox_batch(wake.changed(), deadline).await;
        assert_eq!(
            drain_message_outbox_once(&pool, &registry, "notify-worker").await,
            1
        );
    })
    .await
    .expect("commit wakes and drains the row before the idle fallback");
    timeout(Duration::from_secs(1), second.changed())
        .await
        .expect("the first consumer cannot steal the second consumer's signal");
    assert!(
        timeout(Duration::from_millis(100), routines.changed())
            .await
            .is_err()
    );

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE message_outbox DISABLE TRIGGER adk_outbox_wakeup")
        .execute(&mut *tx)
        .await
        .unwrap();
    let missed = message_outbox::enqueue_outbox_pg_on_tx_with_ttl(
        &mut tx,
        OutboxMessage {
            content: "unannounced durable output",
            ..enqueue
        },
        0,
    )
    .await
    .unwrap()
    .unwrap();
    sqlx::query("ALTER TABLE message_outbox ENABLE TRIGGER adk_outbox_wakeup")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let deadline = Instant::now() + FALLBACK;
    assert!(
        timeout(
            Duration::from_millis(100),
            wait_for_outbox_batch(wake.changed(), deadline)
        )
        .await
        .is_err(),
        "the second row models a durable enqueue whose notification was lost"
    );
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT pg_terminate_backend($1)")
            .bind(initial_pid)
            .fetch_one(pool.as_ref())
            .await
            .unwrap()
    );
    timeout(
        Duration::from_secs(4),
        wait_for_outbox_batch(wake.changed(), deadline),
    )
    .await
    .expect("re-LISTEN immediately triggers a compensating sweep");
    let pids = listener_pids().await;
    assert_eq!(pids.len(), 1);
    assert_ne!(pids[0], initial_pid);
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "reconnected-notify-worker").await,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT status FROM message_outbox WHERE id IN ($1, $2) ORDER BY id"
        )
        .bind(first)
        .bind(missed)
        .fetch_all(pool.as_ref())
        .await
        .unwrap(),
        ["sent", "sent"]
    );
    assert_eq!(discord.posts().len(), 2);
    drop((wake, second, routines));
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn i10742_a_stall_notice_made_while_discord_blocks_arrives_with_the_time_it_was_made_pg() {
    use crate::services::tui_o::{alarm::AlarmRouter, writer::WriterAlarm};
    use std::sync::atomic::Ordering;

    let _isolation = Isolation::new();
    let (_db, pool) = database("stall notice made while Discord blocks").await;
    let discord = Discord::new().await;
    let registry = discord.registry().await;
    discord.blocked.store(true, Ordering::SeqCst);
    let clock = || {
        let now = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Seoul);
        now.format("%H:%M").to_string()
    };
    let before = clock();
    AlarmRouter::for_process(None, Some(pool.as_ref().clone())).raise_at_for_test(
        CHANNEL,
        &WriterAlarm::SpoolFull,
        std::time::Instant::now(),
    );
    let after = clock();
    let queued = crate::test_support::wait::poll_within(
        async || {
            sqlx::query_as::<_, (i64, String)>("SELECT id, content FROM message_outbox")
                .fetch_optional(pool.as_ref())
                .await
                .unwrap()
                .ok_or_else(|| "the notice is not queued yet".into())
        },
        std::time::Duration::from_secs(15),
        "queued stall notice",
    );
    let (id, made) = queued.await.expect("the notice must be queued");
    drain_message_outbox_once(&pool, &registry, "blocked-consumer").await;
    assert!(discord.posts().is_empty());
    let (status, error): (String, Option<String>) =
        sqlx::query_as("SELECT status, error FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
    assert_eq!(status, "pending", "{error:?}");

    discord.blocked.store(false, Ordering::SeqCst);
    sqlx::query("UPDATE message_outbox SET next_attempt_at=NOW() WHERE id=$1")
        .bind(id)
        .execute(pool.as_ref())
        .await
        .unwrap();
    drain_message_outbox_once(&pool, &registry, "recovered-consumer").await;
    let posts = discord.posts();
    assert_eq!(posts.len(), 1, "{posts:?}");
    let arrived = posts[0].1["components"][0]["components"][0]["content"].as_str();
    let arrived = arrived.unwrap();
    assert!(arrived.contains(&made), "{arrived}");
    assert!(
        made.starts_with(&before) || made.starts_with(&after),
        "{made}"
    );
}

#[tokio::test]
async fn text_claims_skip_historical_images_and_preserve_order_and_lease_pg() {
    use super::claim::{
        claim_pending_message_outbox_batch_pg, holds_claim_lease_pg, next_wakeup_delay,
    };
    use super::settle::settle_outbox_lease_pg;
    use std::time::Duration;
    let db = DispatchPostgresTestDb::create(
        "agentdesk_text_outbox",
        "text claim with historical images",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let image = |status: &'static str, key: &'static str| {
        let pool = &pool;
        async move {
            sqlx::query_scalar::<_, i64>(
            "INSERT INTO message_outbox (target, content, bot, source, session_key, status, claim_owner, claimed_at, attachment_filename, attachment_content_type, attachment_data)
             VALUES ('channel:7001', 'historical', 'notify', 'headless_turn', $1, $2,
                     CASE WHEN $2='processing' THEN 'historical-owner' END,
                     CASE WHEN $2='processing' THEN NOW()-INTERVAL '1 day' END,
                     'fixture.png', 'image/png', $3) RETURNING id"
        ).bind(key).bind(status).bind(b"historical-bytes".as_slice()).fetch_one(pool).await.unwrap()
        }
    };
    let text = |content: &'static str, key: &'static str| OutboxMessage {
        target: "channel:7001",
        content,
        bot: "notify",
        source: "system",
        reason_code: None,
        session_key: Some(key),
    };
    let pending_image = image("pending", "remote-request:r1:image-pending").await;
    let first_message = text("first text", "remote-request:r1:first");
    let first =
        message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(&pool, first_message)
            .await
            .unwrap();
    let stale_image = image("processing", "remote-request:r1:image-stale").await;
    let second = message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        &pool,
        text("second text", "remote-request:r1:second"),
    )
    .await
    .unwrap();
    let independent = message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        &pool,
        text("independent text", "independent"),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE message_outbox SET status='processing', claim_owner='old-text', claimed_at=NOW()-INTERVAL '1 day', retry_count=2 WHERE id=$1")
        .bind(second).execute(&pool).await.unwrap();

    let images = || async {
        sqlx::query_as::<_, (i64, String, Option<String>, Option<chrono::DateTime<chrono::Utc>>, Vec<u8>)>(
            "SELECT id, status, claim_owner, claimed_at, attachment_data FROM message_outbox WHERE id=ANY($1) ORDER BY id"
        ).bind(vec![pending_image, stale_image]).fetch_all(&pool).await.unwrap()
    };
    let original = images().await;
    assert_eq!(original.len(), 2);
    assert_eq!(
        (&original[0].1, &original[1].1),
        (&"pending".to_string(), &"processing".to_string())
    );
    assert!(
        original
            .iter()
            .all(|row| row.4.as_slice() == b"historical-bytes")
    );
    let refused = sqlx::query("UPDATE message_outbox SET status='processing', claim_owner='unqualified', claimed_at=NOW() WHERE id=$1")
        .bind(pending_image).execute(&pool).await.unwrap_err();
    assert_eq!(
        refused
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref(),
        Some("55000")
    );

    let batch = claim_pending_message_outbox_batch_pg(&pool, "text-before").await;
    assert_eq!(
        batch.iter().map(|row| row.id).collect::<Vec<_>>(),
        [first, independent]
    );
    let delivery = batch[0].delivery_ids();
    assert!(holds_claim_lease_pg(&pool, &batch[0]).await.unwrap());
    assert!(settle_outbox_lease_pg(&pool, &batch[1], None).await);
    sqlx::query("UPDATE message_outbox SET claimed_at=NOW()-INTERVAL '1 day' WHERE id=$1")
        .bind(first)
        .execute(&pool)
        .await
        .unwrap();
    let reclaimed = claim_pending_message_outbox_batch_pg(&pool, "text-after").await;
    assert_eq!(
        reclaimed.iter().map(|row| row.id).collect::<Vec<_>>(),
        [first]
    );
    assert_eq!(reclaimed[0].delivery_ids(), delivery);
    assert!(!holds_claim_lease_pg(&pool, &batch[0]).await.unwrap());
    assert!(!settle_outbox_lease_pg(&pool, &batch[0], None).await);
    assert!(settle_outbox_lease_pg(&pool, &reclaimed[0], None).await);
    let next = claim_pending_message_outbox_batch_pg(&pool, "text-next").await;
    assert_eq!(next.iter().map(|row| row.id).collect::<Vec<_>>(), [second]);
    assert_eq!(next[0].retry_count, 2);
    assert!(settle_outbox_lease_pg(&pool, &next[0], None).await);
    assert_eq!(
        message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(&pool, first_message)
            .await
            .unwrap(),
        first
    );
    assert!(
        claim_pending_message_outbox_batch_pg(&pool, "text-final")
            .await
            .is_empty()
    );
    assert_eq!(
        next_wakeup_delay(&pool, Duration::from_secs(60), Duration::from_millis(500))
            .await
            .unwrap(),
        Duration::from_secs(60)
    );
    assert_eq!(images().await, original);
    assert!(sqlx::query_scalar::<_, bool>("SELECT bool_and(attachment_filename IS NULL AND attachment_content_type IS NULL AND attachment_data IS NULL AND status='sent') FROM message_outbox WHERE id=ANY($1)")
        .bind(vec![first,second,independent]).fetch_one(&pool).await.unwrap());
    pool.close().await;
    db.drop().await;
}

async fn notice_row(pool: &PgPool, key: &str, card: serde_json::Value) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO message_outbox(target, content, bot, source, reason_code, dedupe_key, session_notice)
         VALUES($1, '글 한 줄', 'notify', 'system', 'project_item', $2, $3) RETURNING id",
    )
    .bind(TARGET)
    .bind(key)
    .bind(card)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn status_after(pool: &Arc<PgPool>, registry: &Arc<HealthRegistry>, id: i64) -> String {
    sqlx::query("UPDATE message_outbox SET next_attempt_at=NULL WHERE id=$1")
        .bind(id)
        .execute(pool.as_ref())
        .await
        .unwrap();
    assert_eq!(drain_message_outbox_once(pool, registry, "cards").await, 1);
    sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool.as_ref())
        .await
        .unwrap()
}

fn shown(text: &str) -> String {
    text.replace(['\u{200B}', '\u{200C}'], "")
}

#[tokio::test]
async fn notice_cards_post_once_through_restart_refusal_and_lost_receipt_pg() {
    let _isolation = Isolation::new();
    let (db, pool) = database("notice card once").await;
    let discord = Discord::new().await;
    let registry = discord.registry().await;
    let hidden = ["fixture", "value"].join("-");
    let title = format!("제목 password={hidden}");
    let decision = "https://discord.com/channels/1234/5678/9012";
    let body = concat!(
        "[PR 보기](<https://github.com/lab/repo/pull/7>) · ",
        "[작업 대화 보기](<https://discord.com/channels/1234/5555>) · ",
        "[일감 보기](<https://desk.example.com/projects?id=lab&item=doc>)"
    );
    let card = serde_json::json!({"version":2,"kind":"person","stage":"리뷰","title":title,"project":"문서",
        "links":[["결정 보기",decision]],"body":body});
    let died = async |id: i64, started: bool| {
        sqlx::query(
            "UPDATE message_outbox SET status='processing', claim_owner='dead', sent_at=NULL,
                 claimed_at=NOW()-INTERVAL '1 day', session_notice=CASE WHEN $2
                     THEN session_notice || jsonb_build_object('started', NOW()) ELSE session_notice END
             WHERE id=$1",
        )
        .bind(id)
        .bind(started)
        .execute(pool.as_ref())
        .await
        .unwrap();
    };
    let posts = || discord.posts().len();
    let fate = |fates: &[&'static str]| {
        let mut next = discord.fates.lock().unwrap();
        next.clear();
        next.extend(fates);
    };

    let id = notice_row(&pool, "after-post", card.clone()).await;
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    died(id, false).await;
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    assert_eq!(posts(), 1, "a restart after the post finds the card");
    let sent = discord.posts();
    let parts = sent[0].1["components"][0]["components"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert!(shown(parts[0]["content"].as_str().unwrap()).contains(body));
    let buttons = parts[1]["components"].as_array().unwrap();
    assert_eq!(buttons.len(), 1);
    assert_eq!(buttons[0]["label"], "결정 보기");
    assert_eq!(buttons[0]["url"], decision);

    let id = notice_row(&pool, "before-post", card.clone()).await;
    died(id, true).await;
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    assert_eq!(posts(), 2, "a restart before the post sends the card");

    let id = notice_row(&pool, "dropped", card.clone()).await;
    fate(&["dropped"; 8]);
    assert_eq!(status_after(&pool, &registry, id).await, "pending");
    fate(&[]);
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    let sent = discord.posts().split_off(2);
    assert!(
        sent.len() > 1
            && sent
                .iter()
                .all(|post| post.1["nonce"] == sent[0].1["nonce"])
    );

    let before = posts();
    let id = notice_row(&pool, "lost", card.clone()).await;
    fate(&["lost"]);
    if status_after(&pool, &registry, id).await == "pending" {
        assert_eq!(status_after(&pool, &registry, id).await, "sent");
    }
    let sent = discord.posts().split_off(before);
    assert!(
        sent.iter()
            .all(|post| post.1["nonce"] == sent[0].1["nonce"])
    );

    for refusal in ["refused", "forbidden"] {
        let before = posts();
        let id = notice_row(&pool, refusal, card.clone()).await;
        fate(&[refusal]);
        assert_eq!(status_after(&pool, &registry, id).await, "sent");
        let sent = discord.posts().split_off(before);
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[1].1["components"].is_null());
        let text = shown(sent[1].1["content"].as_str().unwrap());
        assert!(
            text.starts_with("`리뷰에 답해 주세요`\n**제목 password="),
            "{text}"
        );
        assert!(text.contains(body) && !text.contains(&hidden));
        assert!(text.contains(&format!("[결정 보기](<{decision}>)")));
        died(id, true).await;
        assert_eq!(status_after(&pool, &registry, id).await, "sent");
        assert_eq!(posts(), before + 2, "the text is not sent again");
    }

    let id = notice_row(&pool, "unknown", card).await;
    died(id, true).await;
    fate(&["unreadable"]);
    let before = posts();
    assert_eq!(status_after(&pool, &registry, id).await, "held");
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "cards").await,
        0
    );
    assert_eq!(posts(), before, "an unknown receipt sends neither");
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_merge_card_keeps_every_item_through_edits_deletion_and_restart_pg() {
    use crate::domain::outbound::outbox::{CardItem, CardNotice};
    let _isolation = Isolation::new();
    let (db, pool) = database("merge card").await;
    let discord = Discord::new().await;
    let registry = discord.registry().await;
    let append = async |number: u64| {
        let item = CardItem {
            key: format!("project:doc:merged:{number}"),
            title: format!("일감 {number}"),
            url: format!("https://github.com/lab/repo/pull/{number}"),
        };
        let card = CardNotice {
            stage: Some("1월 2일".into()),
            items: vec![item],
            ..CardNotice::new("merges", String::new(), Some("문서"), [])
        };
        let mut conn = pool.acquire().await.unwrap();
        let to = ("notify", CHANNEL);
        let key = ("project_merges", "project:doc:merges:2027-01-02:");
        crate::db::message_outbox::append_item(&mut conn, to, key, &card)
            .await
            .unwrap();
    };
    let sent = |method: &str| -> Vec<serde_json::Value> {
        let seen = discord.seen.lock().unwrap();
        let bodies = seen.iter().filter(|(by, ..)| by == method);
        bodies.map(|(.., body)| body.clone()).collect()
    };
    let links = |body: &serde_json::Value| -> Vec<u64> {
        let parts = body["components"][0]["components"].as_array().unwrap();
        let first = &parts[1]["accessory"];
        assert_eq!(first["label"], "PR 보기");
        let rest = parts[2..].iter().map(|part| {
            assert_eq!(part["type"], 10);
            let text = part["content"].as_str().unwrap();
            text.split_once("[PR 보기](<")
                .unwrap()
                .1
                .strip_suffix(">)")
                .unwrap()
        });
        let urls = std::iter::once(first["url"].as_str().unwrap()).chain(rest);
        urls.map(|url| url.rsplit('/').next().unwrap().parse().unwrap())
            .collect()
    };
    append(1).await;
    let id: i64 = sqlx::query_scalar("SELECT id FROM message_outbox")
        .fetch_one(pool.as_ref())
        .await
        .unwrap();
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    append(2).await;
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    let edits = sent("PATCH");
    assert_eq!((sent("POST").len(), edits.len()), (1, 1));
    assert_eq!(links(&edits[0]), [1, 2]);

    append(3).await;
    let batch = super::claim::claim_pending_message_outbox_batch_pg(&pool, "busy").await;
    let shown = serde_json::json!({"shown":3});
    crate::db::message_outbox::patch_card(&pool, batch[0].lease(), shown)
        .await
        .unwrap()
        .expect("the lease holds");
    append(4).await;
    assert!(super::settle::settle_outbox_lease_pg(&pool, &batch[0], None).await);
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    assert_eq!(links(sent("PATCH").last().unwrap()), [1, 2, 3, 4]);

    append(5).await;
    discord.fates.lock().unwrap().push_back("deleted");
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    let posts = sent("POST");
    assert_eq!(posts.len(), 2, "a deleted card comes back once");
    assert_eq!(links(&posts[1]), [1, 2, 3, 4, 5]);

    append(6).await;
    sqlx::query(
        "UPDATE message_outbox SET status='processing', claim_owner='dead', claimed_at=NOW()-INTERVAL '1 day',
             session_notice = session_notice || jsonb_build_object(
                 'started', NOW(), 'posting', 5, 'message_id', NULL, 'shown', 0) WHERE id=$1",
    )
    .bind(id)
    .execute(pool.as_ref())
    .await
    .unwrap();
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    assert_eq!(sent("POST").len(), 2, "a restart after the post edits it");
    assert_eq!(links(sent("PATCH").last().unwrap()), [1, 2, 3, 4, 5, 6]);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn an_owner_bot_that_cannot_post_leaves_one_card_to_the_notify_bot_pg() {
    let _isolation = Isolation::new();
    let (db, pool) = database("owner bot away").await;
    let discord = Discord::new().await;
    let registry = discord.registry().await;
    let card =
        serde_json::json!({"version":2,"kind":"person","stage":"리뷰","title":"제목","links":[]});
    let owned = async |key: &str| {
        let id = notice_row(&pool, key, card.clone()).await;
        sqlx::query("UPDATE message_outbox SET bot = 'claude' WHERE id = $1")
            .bind(id)
            .execute(pool.as_ref())
            .await
            .unwrap();
        id
    };
    let senders = || -> Vec<String> { discord.posts().into_iter().map(|(by, _)| by).collect() };
    let (notify, owner) = (format!("Bot {NOTIFY}"), format!("Bot {PROVIDER}"));

    let id = owned("away").await;
    assert_eq!(status_after(&pool, &registry, id).await, "pending");
    assert!(
        senders().is_empty(),
        "a bot still starting gets one more try"
    );
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    assert_eq!(senders(), [notify.clone()]);

    let _provider = crate::services::chat::session_notice_delivery::register_test_provider(
        &registry,
        "claude",
        CHANNEL,
        discord.provider.clone(),
        pool.as_ref().clone(),
    )
    .await;
    let id = owned("ready").await;
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    assert_eq!(senders(), [notify.clone(), owner.clone()]);

    discord
        .barred
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let id = owned("barred").await;
    assert_eq!(status_after(&pool, &registry, id).await, "sent");
    assert_eq!(senders(), [notify.clone(), owner, notify]);
    pool.close().await;
    db.drop().await;
}
