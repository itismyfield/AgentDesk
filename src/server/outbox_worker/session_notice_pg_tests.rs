use super::drain_message_outbox_once;
use crate::db::dispatch_test_db::DispatchPostgresTestDb;
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::health::HealthRegistry;
use crate::services::message_outbox::{self, OutboxMessage};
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
        let app = axum::Router::new().fallback(move |request: Request<Body>| {
            let recorded = recorded.clone();
            let refused = refusing.load(std::sync::atomic::Ordering::SeqCst);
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
                recorded.lock().unwrap().push((method.to_string(), authorization, body.clone()));
                let Some(channel) = channel else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                let channel_path = format!("/api/v10/channels/{channel}");
                if method == Method::GET && path == channel_path {
                    axum::Json(serde_json::json!({
                        "id": channel.to_string(), "type": 0, "name": "notify-inline-fixture",
                        "guild_id": "72280701", "position": 0, "permission_overwrites": [],
                        "nsfw": false, "parent_id": null
                    })).into_response()
                } else if method == Method::POST && path == format!("{channel_path}/messages") {
                    axum::Json(serde_json::json!({
                        "id": (channel + 99).to_string(), "channel_id": channel.to_string(),
                        "author": { "id":"72280798", "username":"fixture", "discriminator":"0001", "avatar":null, "bot":true },
                        "content": body["content"], "timestamp":"2026-10-23T00:00:00+00:00",
                        "edited_timestamp":null, "tts":false, "mention_everyone":false,
                        "mentions":[], "mention_roles":[], "attachments":[], "embeds":[], "pinned":false, "type":0
                    })).into_response()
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
        let registry = Arc::new(HealthRegistry::new());
        registry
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
    let _provider_rest = crate::services::discord::session_notice_delivery::register_test_provider(
        &registry,
        "claude",
        CHANNEL,
        discord.provider.clone(),
        pool.as_ref().clone(),
    )
    .await;
    let resolved = crate::services::discord::session_notice_delivery::channel_provider(
        &registry,
        poise::serenity_prelude::ChannelId::new(CHANNEL),
        None,
    )
    .await
    .expect("unhinted lookup must resolve the actual channel owner");
    assert_eq!(resolved.as_str(), "claude");
    assert!(
        crate::services::discord::session_notice_delivery::channel_provider(
            &registry,
            poise::serenity_prelude::ChannelId::new(CHANNEL + 1),
            None,
        )
        .await
        .is_err(),
        "one registered provider must not claim an unrelated unbound channel"
    );
    {
        let ambiguous = discord.registry().await;
        let _claude_rest =
            crate::services::discord::session_notice_delivery::register_test_provider(
                &ambiguous,
                "claude",
                CHANNEL,
                discord.provider.clone(),
                pool.as_ref().clone(),
            )
            .await;
        let _codex_rest =
            crate::services::discord::session_notice_delivery::register_test_provider(
                &ambiguous,
                "codex",
                CHANNEL,
                discord.provider.clone(),
                pool.as_ref().clone(),
            )
            .await;
        assert!(
            crate::services::discord::session_notice_delivery::channel_provider(
                &ambiguous,
                poise::serenity_prelude::ChannelId::new(CHANNEL),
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
    assert_eq!(posts[0].1["content"], display["content"]);
    assert_inline(posts[0].1["content"].as_str().unwrap());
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
    assert_eq!(posts[1].0, format!("Bot {PROVIDER}"));
    let content = posts[1].1["content"].as_str().unwrap();
    assert_inline(content);
    let (visible, marked) =
        crate::domain::outbound::alert_origin::strip_operational_alert_origin(content);
    assert!(
        marked,
        "overflow provider POST must retain its non-turn origin"
    );
    assert_eq!(
        visible,
        designation(&pool, overflow).await.unwrap()["content"]
            .as_str()
            .unwrap()
    );
    reopened.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn unmarked_legacy_pending_and_stale_processing_keep_notify_and_original_payload_pg() {
    let _isolation = Isolation::new();
    let (db, pool) = database("unmarked legacy rows retain frozen old display").await;
    let discord = Discord::new().await;
    let registry = discord.registry().await;
    let _provider_rest = crate::services::discord::session_notice_delivery::register_test_provider(
        &registry,
        "claude",
        CHANNEL,
        discord.provider.clone(),
        pool.as_ref().clone(),
    )
    .await;
    for (state, session) in [
        ("pending", "legacy-pending"),
        ("processing", "legacy-stale"),
    ] {
        let mut tx = pool.begin().await.unwrap();
        let id = message_outbox::enqueue_outbox_pg_on_tx_with_ttl(
            &mut tx,
            OutboxMessage {
                target: TARGET,
                content: ORIGINAL,
                bot: "notify",
                source: "lifecycle_notifier",
                reason_code: Some(REASON),
                session_key: Some(session),
            },
            0,
        )
        .await
        .unwrap()
        .unwrap();
        sqlx::query(
            "UPDATE message_outbox SET session_notice=NULL,status=$2,
             claim_owner='dead-worker',claimed_at=NOW()-INTERVAL '1 day' WHERE id=$1",
        )
        .bind(id)
        .bind(state)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(
            designation(&pool, id).await.is_none(),
            "legacy fixture must have SQL NULL display metadata"
        );
    }
    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "legacy-restarted-worker").await,
        2
    );
    let posts = discord.posts();
    assert_eq!(posts.len(), 2);
    for (authorization, body) in posts {
        assert_eq!(
            authorization,
            format!("Bot {NOTIFY}"),
            "legacy must retain notify and original payload even when a provider owner is available"
        );
        assert_eq!(
            body["content"], ORIGINAL,
            "legacy must retain notify and original payload; no delivery-time reformatting"
        );
    }
    let sent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE status='sent' AND session_notice IS NULL",
    )
    .fetch_one(pool.as_ref())
    .await
    .unwrap();
    assert_eq!(sent, 2);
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
    let _provider_rest = crate::services::discord::session_notice_delivery::register_test_provider(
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
    assert_inline(posts[0].1["content"].as_str().unwrap());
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
async fn user_content_ops_and_unlisted_sources_remain_sql_null_display_pg() {
    let _isolation = Isolation::new();
    let (db, pool) = database("user content and unrelated source boundaries").await;
    for (source, reason) in [
        ("system", None),
        ("headless_turn", Some("headless.delivery")),
        ("routine-runtime", Some("routine.result")),
        ("github_sync", Some("github_sync.terminal_open_issue")),
        ("lifecycle_notifier", Some("lifecycle.not-a-session-status")),
        ("lifecycle_notifier", Some("lifecycle.soft_clear")),
    ] {
        let id = message_outbox::enqueue_outbox_pg_returning_id(
            &pool,
            OutboxMessage {
                target: TARGET,
                content: ORIGINAL,
                bot: "notify",
                source,
                reason_code: reason,
                session_key: Some(SESSION),
            },
        )
        .await
        .unwrap()
        .expect("source-boundary fixture must enqueue a row");
        assert!(
            designation(&pool, id).await.is_none(),
            "user content/ops/unlisted source must stay SQL NULL: {source}/{reason:?}"
        );
    }
    for (index, (source, reason)) in [
        ("lifecycle_notifier", "lifecycle.monitor_auto_turn"),
        ("lifecycle_notifier", "lifecycle.monitor_auto_turn.deferred"),
        ("lifecycle_notifier", "lifecycle.session_resume_failed"),
        ("lifecycle_notifier", "lifecycle.mcp_credential_change"),
        ("lifecycle_notifier", "codex_goal_clear_active_turn"),
        ("lifecycle_notifier", "codex_goal_clear"),
        ("lifecycle_notifier", "codex_goal_pause_ignored"),
        ("lifecycle_notifier", "codex_goal_resume_ignored"),
        ("lifecycle_notifier", "codex_local_control"),
        ("lifecycle_notifier", "codex_unsupported_control"),
        ("queue_overflow_notice", "queue_overflow.evict"),
        ("adopt_fence_forward_notice", "adopt.fence_forward"),
    ]
    .into_iter()
    .enumerate()
    {
        let session = format!("notice-matrix-{index}");
        let id = message_outbox::enqueue_outbox_pg_returning_id(
            &pool,
            OutboxMessage {
                target: TARGET,
                content: "⚠️ requester <@100000000000000021> · <@!100000000000000021> · <@&100000000000000021> · <@123>\nmore",
                bot: "notify",
                source,
                reason_code: Some(reason),
                session_key: Some(&session),
            },
        )
        .await
        .unwrap()
        .expect("whitelist matrix must enqueue a row");
        let display = designation(&pool, id).await.unwrap_or_else(|| {
            panic!("every automatic status source must freeze its provider display at enqueue: {source}/{reason}")
        });
        assert_eq!(display["version"], 1);
        assert!(
            display["provider_hint"].is_null(),
            "an unknown eligible owner still opts in: {source}/{reason}"
        );
        let content = display["content"].as_str().unwrap();
        assert_inline(content);
        assert!(
            content.contains("(+1줄)"),
            "matrix preview preserves omitted-line count: {source}/{reason}"
        );
        assert!(
            !content.contains("<@"),
            "mentions must stay escaped: {source}/{reason}"
        );
    }
    sqlx::query(
        "INSERT INTO agents(id,name,provider,discord_channel_id,discord_channel_cc,discord_channel_cdx)
         VALUES('inline-binding-claude','inline binding','codex','72280702',$1,'72280701')",
    ).bind(CHANNEL.to_string()).execute(pool.as_ref()).await.unwrap();
    let bound = message_outbox::enqueue_outbox_pg_returning_id(
        &pool,
        OutboxMessage {
            target: TARGET,
            content: ORIGINAL,
            bot: "notify",
            source: "lifecycle_notifier",
            reason_code: Some(REASON),
            session_key: Some("AgentDesk-codex-binding-precedence"),
        },
    )
    .await
    .unwrap()
    .expect("binding precedence fixture must enqueue");
    let display = designation(&pool, bound)
        .await
        .expect("binding precedence notice must opt in");
    assert_eq!(
        display["provider_hint"], "claude",
        "explicit channel binding wins over configured provider and session locator"
    );
    sqlx::query(
        "INSERT INTO agents(id,name,provider,discord_channel_id)
         VALUES('inline-binding-codex','conflicting inline binding','codex',$1)",
    )
    .bind(CHANNEL.to_string())
    .execute(pool.as_ref())
    .await
    .unwrap();
    let ambiguous = message_outbox::enqueue_outbox_pg_returning_id(
        &pool,
        OutboxMessage {
            target: TARGET,
            content: ORIGINAL,
            bot: "notify",
            source: "lifecycle_notifier",
            reason_code: Some(REASON),
            session_key: Some("AgentDesk-claude-binding-ambiguity"),
        },
    )
    .await
    .unwrap()
    .expect("binding ambiguity fixture must enqueue");
    let display = designation(&pool, ambiguous)
        .await
        .expect("ambiguous binding still freezes provider display");
    assert!(
        display["provider_hint"].is_null(),
        "conflicting channel bindings must not choose a provider from the session locator"
    );
    let mut tx = pool.begin().await.unwrap();
    let attachment = message_outbox::enqueue_outbox_pg_on_tx_with_ttl_and_attachment_for_test(
        &mut tx,
        OutboxMessage {
            target: TARGET,
            content: ORIGINAL,
            bot: "notify",
            source: "lifecycle_notifier",
            reason_code: Some(REASON),
            session_key: Some("attachment-boundary"),
        },
        0,
        Some(message_outbox::OutboxAttachment {
            filename: "fixture.txt",
            content_type: "text/plain",
            data: b"user content",
        }),
    )
    .await
    .unwrap()
    .unwrap();
    tx.commit().await.unwrap();
    assert!(
        designation(&pool, attachment).await.is_none(),
        "user attachment content must retain its original delivery surface"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn explicit_autoqueue_notice_does_not_convert_arbitrary_system_content_pg() {
    use crate::domain::outbound::alert_origin::strip_operational_alert_origin;
    use adk_discord::services::discord::task_notification_delivery::TaskCardEvent;
    use adk_discord::services::discord::turn_admission::is_allowed_turn_sender;

    let _isolation = Isolation::new();
    let (db, pool) = database("production completion and explicit notice boundary").await;
    let discord = Discord::new().await;
    let registry = discord.registry().await;
    let _provider_rest = crate::services::discord::session_notice_delivery::register_test_provider(
        &registry,
        "claude",
        CHANNEL,
        discord.provider.clone(),
        pool.as_ref().clone(),
    )
    .await;
    let mut tx = pool.begin().await.unwrap();
    let message = OutboxMessage {
        target: TARGET,
        content: "자동큐 완료: agent run\nsecond line",
        bot: "notify",
        source: "system",
        reason_code: None,
        session_key: Some(SESSION),
    };
    let eligible = OutboxMessage {
        source: "lifecycle_notifier",
        reason_code: Some(REASON),
        content: "✅ 상태 안내\nsecond line",
        ..message
    };
    let ordinary = message_outbox::enqueue_outbox_pg_on_tx_with_ttl(&mut tx, message, 0)
        .await
        .unwrap()
        .unwrap();
    let designated = message_outbox::enqueue_outbox_pg_on_tx_with_ttl(&mut tx, eligible, 0)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        designation(&pool, ordinary).await.is_none(),
        "arbitrary system content must not inherit the completion display contract"
    );
    let display = designation(&pool, designated)
        .await
        .expect("the eligible lifecycle notice freezes its provider display");
    assert_eq!(display["version"], 1);
    assert_eq!(display["provider_hint"], "claude");
    let content = display["content"].as_str().unwrap();
    assert_inline(content);
    assert!(
        content.starts_with("-# ✅ "),
        "explicit status keeps its success icon: {content:?}"
    );
    assert!(content.contains("(+1줄)"));
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT bot,content FROM message_outbox ORDER BY id")
            .fetch_all(pool.as_ref())
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![
            ("notify".into(), message.content.into()),
            ("notify".into(), eligible.content.into())
        ]
    );
    let event = TaskCardEvent::from_task_prompt_with_source_event_id(
        CHANNEL,
        "claude",
        SESSION,
        r#"<task-notification><task-id>fixture</task-id><status>completed</status><summary>Background command "fixture task" completed (exit code 0)</summary></task-notification>"#,
        Some("fixture-event"),
    );
    let completion = event
        .enqueue_footer_only_marker(Some(pool.as_ref()))
        .await
        .unwrap();
    assert_eq!(
        event
            .enqueue_footer_only_marker(Some(pool.as_ref()))
            .await
            .unwrap(),
        completion
    );
    let (bot, raw, reason): (String, String, String) =
        sqlx::query_as("SELECT bot,content,reason_code FROM message_outbox WHERE id=$1")
            .bind(completion)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
    assert_eq!(bot, "claude");
    assert_eq!(reason, "lifecycle.background_task_complete");
    assert_eq!(raw, event.footer_only_marker_content());
    assert!(designation(&pool, completion).await.is_none());
    let (visible, marked) = strip_operational_alert_origin(&raw);
    assert!(marked);
    assert_inline(&visible);
    assert_eq!(visible, "-# ✅ 끝남 · fixture task");
    assert!(!is_allowed_turn_sender(&[42], None, 42, true, &raw));

    assert_eq!(
        drain_message_outbox_once(&pool, &registry, "completion-worker").await,
        3
    );
    let posts = discord.posts();
    assert_eq!(posts.len(), 3);
    for (token, body) in [
        (NOTIFY, message.content),
        (PROVIDER, content),
        (PROVIDER, raw.as_str()),
    ] {
        assert_eq!(
            posts
                .iter()
                .filter(|(auth, post)| auth == &format!("Bot {token}") && post["content"] == body)
                .count(),
            1
        );
    }
    let reopened = db.connect_and_migrate().await;
    assert_eq!(
        event
            .enqueue_footer_only_marker(Some(&reopened))
            .await
            .unwrap(),
        completion
    );
    assert_eq!(
        drain_message_outbox_once(
            &Arc::new(reopened.clone()),
            &registry,
            "completion-restarted-worker"
        )
        .await,
        0
    );
    assert_eq!(discord.posts().len(), 3);
    reopened.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn outbox_commit_fans_out_and_reconnect_sweeps_without_polling_pg() {
    use super::{BUSY_RETRY, claim::next_wakeup_delay, wait_for_outbox_batch};
    use crate::services::discord::pg_wakeup::{FALLBACK, Topic, subscribe};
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

#[tokio::test(start_paused = true)]
async fn outbox_wait_uses_deadline_without_short_idle_ticks() {
    use super::wait_for_outbox_batch;
    use crate::services::discord::pg_wakeup::FALLBACK;
    use std::{future::pending, time::Duration};
    use tokio::time::{Instant, timeout};

    let before = Instant::now();
    let fallback_at = before + FALLBACK;
    assert!(
        timeout(
            Duration::from_secs(6),
            wait_for_outbox_batch(pending(), fallback_at)
        )
        .await
        .is_err()
    );
    let due = Instant::now() + Duration::from_secs(2);
    wait_for_outbox_batch(pending(), due).await;
    assert_eq!(Instant::now(), due);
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
    let arrived = posts[0].1["content"].as_str().unwrap();
    assert!(arrived.contains(&made), "{arrived}");
    assert!(
        made.starts_with(&before) || made.starts_with(&after),
        "{made}"
    );
}
