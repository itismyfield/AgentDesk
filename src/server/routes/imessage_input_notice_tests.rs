use super::agents_turn_deliver::{
    ADMISSION_ENABLED_FOR_TEST, DELIVERY_PROBE_FOR_TEST, DeliveryProbe,
};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::OWNER_ADOPTS_FOR_TEST as ADOPTS;
use crate::services::discord::health::{
    HealthRegistry, HerdrReadyChannel, claim_kinded, register_inject_runtime,
};
use crate::services::provider::ProviderKind;
use crate::test_support::wait::{WAIT_CAP, await_within};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::IntoResponse,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::{Notify, Semaphore};
use tower::ServiceExt;

pub(super) const ENVELOPE: &str =
    "[아이메시지 요청 · 시험]\n요청 본문\n\n회신: python3 /tmp/imsg_reply.py --origin suffix-guid";

tokio::task_local! {
    pub(super) static ENQUEUE_ATTEMPTS: Arc<AtomicUsize>;
}

struct Fixture {
    db: TestPostgresDb,
    pool: PgPool,
    app: Router,
    shared: Arc<crate::services::discord::SharedData>,
    registry: Arc<HealthRegistry>,
    channel: u64,
    server: tokio::task::AbortHandle,
    rest: crate::services::discord::RestGuardForTest,
    backend: Arc<AtomicUsize>,
    enqueue: Arc<AtomicUsize>,
    discord_posts: Arc<AtomicUsize>,
    dm_creations: Arc<AtomicUsize>,
    fail_posts: Arc<AtomicBool>,
    failed_post_started: Arc<Notify>,
    release_failed_post: Arc<Semaphore>,
    _herdr: Option<HerdrReadyChannel>,
}

impl Fixture {
    async fn new(channel: u64, legacy: bool) -> Self {
        let herdr = (!legacy).then(|| HerdrReadyChannel::claude(channel));
        let mut fixture = Self::with_server_token(channel, legacy, None).await;
        if herdr.is_some() {
            crate::services::discord::host_defer_gate::tests::map_channel(
                &fixture.shared,
                poise::serenity_prelude::ChannelId::new(channel),
                &format!("inject-{channel}"),
            )
            .await;
        }
        fixture._herdr = herdr;
        fixture
    }

    async fn announce(channel: u64, token: &str) -> (crate::config::TestRuntimeRootGuard, Self) {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        crate::services::discord::agentdesk_config::write_bindings_for_test(
            root.path(),
            json!([{
                "id":"imessage-notice-agent", "name":"Notice", "provider":"claude",
                "channels":{"claude":{"id":channel.to_string()}}
            },{
                "id":"imessage-sender", "name":"Sender", "provider":"claude",
                "channels":{"claude":{"id":(channel + 100).to_string()}}
            }]),
        );
        let fixture = Self::with_server_token(channel, false, Some(token)).await;
        (root, fixture)
    }

    async fn post_announce(&self, token: &str, message: &str) -> axum::response::Response {
        self.post_announce_json(
            token,
            json!({"from_agent_id":"imessage-sender", "message":message}),
        )
        .await
    }

    async fn post_announce_json(&self, token: &str, body: Value) -> axum::response::Response {
        let request = Request::builder()
            .method("POST")
            .uri("/agents/imessage-notice-agent/message")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .extension(axum::extract::ConnectInfo(
                "192.0.2.10:1234".parse::<std::net::SocketAddr>().unwrap(),
            ))
            .body(Body::from(body.to_string()))
            .unwrap();
        await_within(self.app.clone().oneshot(request), WAIT_CAP)
            .await
            .unwrap()
    }

    async fn with_server_token(channel: u64, legacy: bool, token: Option<&str>) -> Self {
        let mut config = crate::config::Config::default();
        config.server.auth_token = token.map(str::to_owned);
        let claude = config.providers.entry("claude".into()).or_default();
        claude.tui_hosting = Some(!legacy);
        crate::services::provider_hosting::install_provider_hosting_config(&config);
        let execution =
            crate::services::discord::owner_execution_for_test(&ProviderKind::Claude, channel);
        let expected = if legacy {
            crate::services::discord::OwnerExecutionForTest::NonTuiProvider
        } else {
            crate::services::discord::OwnerExecutionForTest::LocalTui
        };
        assert_eq!(execution, expected);
        let generation = crate::services::discord::runtime_store::generation_path().unwrap();
        std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
        if !generation.exists() {
            std::fs::write(generation, "5").unwrap();
        }
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            "imessage-notice-agent",
            Some(&channel.to_string()),
            None,
        )
        .await;
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            "imessage-sender",
            Some(&(channel + 100).to_string()),
            None,
        )
        .await;
        let registry = Arc::new(HealthRegistry::new());
        let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
        let discord_posts = Arc::new(AtomicUsize::new(0));
        let dm_creations = Arc::new(AtomicUsize::new(0));
        let fail_posts = Arc::new(AtomicBool::new(false));
        let failed_post_started = Arc::new(Notify::new());
        let release_failed_post = Arc::new(Semaphore::new(0));
        let posts = discord_posts.clone();
        let dm = dm_creations.clone();
        let fail = fail_posts.clone();
        let started = failed_post_started.clone();
        let release = release_failed_post.clone();
        let api = Router::new().route("/gateway", axum::routing::get(
            |ws: axum::extract::ws::WebSocketUpgrade| async {
                ws.on_upgrade(|mut socket| async move { while socket.recv().await.is_some() {} })
            })).fallback(axum::routing::any(move |method: axum::http::Method, uri: axum::http::Uri| {
                let posts = posts.clone();
                let dm = dm.clone();
                let fail = fail.clone();
                let started = started.clone();
                let release = release.clone();
                async move {
                let user = |id: &str| json!({"id":id,"username":"notice-user","discriminator":"0","avatar":null});
                if uri.path().contains("/guilds/") && uri.path().contains("/members/") {
                    let id = uri.path().rsplit('/').next().unwrap();
                    return axum::Json(json!({"user":user(id),"nick":"notice-user","roles":[],"deaf":false,"mute":false,"flags":0})).into_response();
                }
                if method == axum::http::Method::POST && uri.path().ends_with("/users/@me/channels") {
                    dm.fetch_add(1, Ordering::SeqCst);
                    return axum::Json(json!({"id":(channel+1000).to_string(),"type":1,"recipients":[user("200")]})).into_response();
                }
                if method == axum::http::Method::POST && uri.path().ends_with("/messages") {
                    let id = 900_001 + posts.fetch_add(1, Ordering::SeqCst);
                    if fail.load(Ordering::SeqCst) {
                        started.notify_one();
                        let _ = await_within(release.acquire(), WAIT_CAP).await;
                        return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"message":"mock discord failure"}))).into_response();
                    }
                    return axum::Json(json!({"id":id.to_string(),"channel_id":channel.to_string(),"author":user("100"),"content":"",
                        "timestamp":"2026-11-06T00:00:00Z","edited_timestamp":null,"tts":false,"mention_everyone":false,
                        "mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"pinned":false,"type":0})).into_response();
                }
                let id = uri.path().rsplit('/').next().unwrap_or("1");
                axum::Json(json!({"id":id,"type":0,"name":"notice-channel","guild_id":"1","position":0,
                    "permission_overwrites":[],"nsfw":false,"parent_id":null})).into_response()
            }}));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let http = Arc::new(
            poise::serenity_prelude::HttpBuilder::new("test-token")
                .proxy(format!("http://{address}"))
                .ratelimiter_disabled(true)
                .build(),
        );
        let server =
            tokio::spawn(async move { axum::serve(listener, api).await.unwrap() }).abort_handle();
        registry
            .set_utility_bot_http_for_tests(
                crate::domain::bot_role::UtilityBotRole::Command,
                http.clone(),
            )
            .await;
        let rest = crate::services::discord::rest_for_test(http.clone());
        let context = crate::services::discord::gateway_context_for_test(
            http,
            format!("ws://{address}/gateway"),
        )
        .await;
        crate::services::discord::ready_gateway_for_test(&shared, context);
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = super::AppState {
            pg_pool: Some(pool.clone()),
            config: Arc::new(config),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: Some(registry.clone()),
            cluster_instance_id: None,
        };
        let app = super::domains::runtime::router(state.clone())
            .merge(super::domains::agents::router(state.clone()))
            .merge(super::domains::ops::router(state.clone()))
            .with_state(state);
        Self {
            db,
            pool,
            app,
            shared,
            registry,
            channel,
            server,
            rest,
            backend: Arc::new(AtomicUsize::new(0)),
            enqueue: Arc::new(AtomicUsize::new(0)),
            discord_posts,
            dm_creations,
            fail_posts,
            failed_post_started,
            release_failed_post,
            _herdr: None,
        }
    }

    async fn call(&self, suffix: &str, body: &Value, obligations: bool) -> (StatusCode, Value) {
        self.call_with_probe(suffix, body, obligations, false).await
    }

    async fn call_with_probe(
        &self,
        suffix: &str,
        body: &Value,
        obligations: bool,
        inherited: bool,
    ) -> (StatusCode, Value) {
        let response = self
            .request_with_probe(suffix, body, obligations, inherited)
            .await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn request_with_probe(
        &self,
        suffix: &str,
        body: &Value,
        obligations: bool,
        inherited: bool,
    ) -> axum::response::Response {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/agents/imessage-notice-agent/{suffix}"))
            .header("content-type", "application/json")
            .extension(super::auth::loopback_peer())
            .body(Body::from(body.to_string()))
            .unwrap();
        let probe = DeliveryProbe {
            calls: self.backend.clone(),
            ..Default::default()
        };
        ADOPTS
            .scope(
                true,
                ADMISSION_ENABLED_FOR_TEST.scope(
                    obligations,
                    ENQUEUE_ATTEMPTS.scope(self.enqueue.clone(), async {
                        if inherited {
                            self.app.clone().oneshot(request).await
                        } else {
                            DELIVERY_PROBE_FOR_TEST
                                .scope(probe, self.app.clone().oneshot(request))
                                .await
                        }
                    }),
                ),
            )
            .await
            .unwrap()
    }

    async fn notices(&self) -> Vec<(String, String, String, Option<String>, Option<String>, bool)> {
        sqlx::query_as("SELECT content, bot, source, reason_code, session_key, dedupe_expires_at IS NULL FROM message_outbox WHERE source = 'imessage_input_notice' ORDER BY id")
            .fetch_all(&self.pool).await.unwrap()
    }

    async fn one(&self, expected: &str) {
        let rows = self.notices().await;
        assert_eq!(rows.len(), 1, "one durable echo: {rows:?}");
        assert_eq!(rows[0].0, expected);
        assert_eq!(
            rows[0].1,
            crate::domain::bot_role::UtilityBotRole::Notify.alias()
        );
        assert_eq!(rows[0].3.as_deref(), Some("imessage_input_notice"));
        assert!(
            rows[0]
                .4
                .as_deref()
                .unwrap()
                .starts_with(&format!("imessage_input_notice:{}:", self.channel))
        );
        assert!(rows[0].5);
    }

    async fn close(self) {
        drop((self.app, self.registry, self.shared));
        self.pool.close().await;
        self.db.drop().await;
        self.server.abort();
        drop(self.rest);
    }
}

fn input(text: &str, origin: Option<&str>) -> Value {
    json!({"text":text,"author_discord_user_id":"200","source":"imessage","origin_id":origin})
}

#[tokio::test(flavor = "current_thread")]
async fn announce_audit_records_verified_actor_once_pg() {
    use crate::api_caller_observability::AuthStrength;
    use crate::domain::outbound::key::ManualOutboundDeliveryId;
    use crate::services::discord::command_audit::CommandActor;
    use crate::services::discord::outbound::send_gate::{
        ManualOutboundOptions, send_message_with_backends_and_delivery_options,
    };

    const CHANNEL: u64 = 7_811_346;
    const TOKEN: &str = "announce-audit-fixture-bearer";
    const MESSAGE: &str = "announce body with fixture-secret-value";
    let (_root, f) = Fixture::announce(CHANNEL, TOKEN).await;
    sqlx::raw_sql(
        "CREATE SEQUENCE inject_stage_attempt;
         CREATE FUNCTION reject_first_inject_stage() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.action = 'inject' AND nextval('inject_stage_attempt') <= 2 THEN
                 RAISE EXCEPTION 'inject pending insert failed';
             END IF;
             RETURN NEW;
         END $$;
         CREATE TRIGGER reject_first_inject_stage BEFORE INSERT ON audit_logs
             FOR EACH ROW EXECUTE FUNCTION reject_first_inject_stage();",
    )
    .execute(&f.pool)
    .await
    .unwrap();

    for (index, (path, body)) in [
        (
            "/agents/imessage-notice-agent/message",
            json!({"from_agent_id":"imessage-sender", "message":MESSAGE}),
        ),
        (
            "/discord/send-to-agent",
            json!({"role_id":"imessage-notice-agent", "message":MESSAGE}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if index == 1 {
            sqlx::query("ALTER TABLE audit_logs ADD CONSTRAINT reject_inject CHECK (action <> 'inject') NOT VALID")
                .execute(&f.pool)
                .await
                .unwrap();
        }
        let request = Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("x-agent-id", "claimed-header-actor")
            .extension(axum::extract::ConnectInfo(
                "192.0.2.10:1234".parse::<std::net::SocketAddr>().unwrap(),
            ))
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = f.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, StatusCode::OK, "{path} {response}");
        assert_eq!(f.discord_posts.load(Ordering::SeqCst), index + 1);
        if index == 1 {
            sqlx::query("ALTER TABLE audit_logs DROP CONSTRAINT reject_inject")
                .execute(&f.pool)
                .await
                .unwrap();
        }
        for _ in 0..2 {
            crate::db::discord_audit::publish_pending(&f.pool, None)
                .await
                .unwrap();
        }
        let rows: Vec<(String, String, Option<String>, Value)> = sqlx::query_as(
            "SELECT entity_type, entity_id, actor, detail FROM audit_logs WHERE action = 'inject' ORDER BY id",
        )
        .fetch_all(&f.pool)
        .await
        .unwrap();
        assert_eq!(
            rows.len(),
            index + 1,
            "one audit row per new announce post after storage recovers"
        );
        assert_eq!(f.discord_posts.load(Ordering::SeqCst), index + 1);
        let detail = json!({
            "channel_id": CHANNEL.to_string(),
            "message_id": response["message_id"],
            "outcome": "discord_posted",
        });
        assert_eq!(
            rows[index],
            (
                "channel".into(),
                CHANNEL.to_string(),
                Some("api:server-admin".into()),
                detail
            )
        );
        let recorded = rows[index].3.to_string();
        assert!(!recorded.contains(MESSAGE));
        assert!(!recorded.contains("fixture-secret-value"));
        assert!(!recorded.contains(TOKEN));
    }

    // Supply the existing internal delivery ID to exercise the real duplicate response.
    let target = format!("channel:{CHANNEL}");
    let delivery_id = ManualOutboundDeliveryId {
        correlation_id: "announce-audit-fixture",
        semantic_event_id: "duplicate",
    };
    let send = |actor| {
        send_message_with_backends_and_delivery_options(
            f.registry.as_ref(),
            Some(&f.pool),
            &target,
            MESSAGE,
            "imessage-sender",
            "announce",
            None,
            Some(delivery_id),
            ManualOutboundOptions {
                command_audit_actor: Some(actor),
                ..Default::default()
            },
        )
    };
    let (status, posted) = send(CommandActor::from(AuthStrength::Loopback)).await;
    assert_eq!(status, "200 OK", "{posted}");
    let posted: Value = serde_json::from_str(&posted).unwrap();
    let (status, duplicate) = send(CommandActor::from(AuthStrength::ServerAdmin)).await;
    assert_eq!(status, "200 OK", "{duplicate}");
    let duplicate: Value = serde_json::from_str(&duplicate).unwrap();
    assert_eq!(duplicate["delivery"], "duplicate");
    assert_eq!(duplicate["message_id"], posted["message_id"]);
    let body = json!({
        "from_agent_id":"imessage-sender", "message":MESSAGE, "prefix":false,
        "correlation_id":delivery_id.correlation_id, "semantic_event_id":delivery_id.semantic_event_id,
    });
    let response = f.post_announce_json(TOKEN, body.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let receipt: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(receipt["message_id"], posted["message_id"]);
    let mut changed = body.clone();
    changed["message"] = json!("changed plan");
    let response = f.post_announce_json(TOKEN, changed).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let conflict: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(
        conflict["error"],
        "delivery ID already bound to another plan"
    );
    for field in ["correlation_id", "semantic_event_id"] {
        let mut partial = body.clone();
        partial.as_object_mut().unwrap().remove(field);
        assert_eq!(
            f.post_announce_json(TOKEN, partial).await.status(),
            StatusCode::BAD_REQUEST
        );
        let mut blank = body.clone();
        blank[field] = json!(" \t");
        assert_eq!(
            f.post_announce_json(TOKEN, blank).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(f.discord_posts.load(Ordering::SeqCst), 3);

    let rows: Vec<(String, Value)> =
        sqlx::query_as("SELECT actor, detail FROM audit_logs WHERE action = 'inject' ORDER BY id")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 3, "the duplicate did not add an audit row");
    assert_eq!(rows[2].0, "api:loopback");
    assert_eq!(
        rows[2].1,
        json!({"channel_id": CHANNEL.to_string(), "message_id": posted["message_id"], "outcome": "discord_posted"})
    );
    f.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn announce_audit_names_an_unauthenticated_sender_as_unverified_pg() {
    let (_root, f) = Fixture::announce(7_811_349, "").await;
    let response = f.post_announce("", "unauthenticated announce").await;
    assert_eq!(response.status(), StatusCode::OK);
    crate::db::discord_audit::publish_pending(&f.pool, None)
        .await
        .unwrap();
    let actors: Vec<String> =
        sqlx::query_scalar("SELECT actor FROM audit_logs WHERE action = 'inject'")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(actors, ["api:unverified:imessage-sender"]);
    f.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn announce_audit_unwritable_spool_prevents_discord_post_pg() {
    const TOKEN: &str = "announce-intent-fixture-bearer";
    let (root, f) = Fixture::announce(7_811_348, TOKEN).await;
    std::fs::write(root.path().join("runtime/discord_audit_spool"), []).unwrap();

    let response = f
        .post_announce(TOKEN, "announce requires audit custody")
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = await_within(to_bytes(response.into_body(), 1 << 20), WAIT_CAP)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["error"], "could not persist command audit intent");
    assert_eq!(f.discord_posts.load(Ordering::SeqCst), 0);
    f.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn announce_audit_pre_post_intent_recovers_on_crash_and_clears_on_failure_pg() {
    use crate::api_caller_observability::AuthStrength;
    use crate::services::discord::command_audit::{self, CommandActor};

    const CHANNEL: u64 = 7_811_347;
    const TOKEN: &str = "announce-intent-fixture-bearer";
    let (root, f) = Fixture::announce(CHANNEL, TOKEN).await;
    let spool_dir = root.path().join("runtime").join("discord_audit_spool");
    let intent_files = || -> Vec<std::path::PathBuf> {
        std::fs::read_dir(&spool_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.contains(".intent.") && name.ends_with(".jsonl"))
            })
            .map(|entry| entry.path())
            .collect()
    };
    let open_intent = || {
        let files = intent_files();
        assert_eq!(files.len(), 1);
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&files[0])
            .unwrap()
    };
    let audit_count = || {
        await_within(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_logs WHERE action = 'inject'")
                .fetch_one(&f.pool),
            WAIT_CAP,
        )
    };
    let recover = || {
        await_within(
            crate::db::discord_audit::publish_pending(&f.pool, None),
            WAIT_CAP,
        )
    };

    f.fail_posts.store(true, Ordering::SeqCst);
    let (response, ()) = tokio::join!(f.post_announce(TOKEN, "failed announce"), async {
        await_within(f.failed_post_started.notified(), WAIT_CAP).await;
        let probe = open_intent();
        assert!(matches!(
            probe.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        recover().await.unwrap();
        assert_eq!(audit_count().await.unwrap(), 0);
        f.release_failed_post.close();
    });
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(intent_files().is_empty());
    recover().await.unwrap();
    assert_eq!(audit_count().await.unwrap(), 0);

    let intent = await_within(
        command_audit::begin_post(
            &f.pool,
            CommandActor::from(AuthStrength::ServerAdmin),
            CHANNEL,
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    drop(intent);
    // A separately opened handle simulates a sender with only OS-level ownership.
    let other_sender = open_intent();
    other_sender.try_lock().unwrap();
    recover().await.unwrap();
    assert_eq!(audit_count().await.unwrap(), 0);
    drop(other_sender);
    for _ in 0..2 {
        recover().await.unwrap();
    }
    assert!(intent_files().is_empty());
    let recovered: Vec<(String, String, Option<String>, Value)> = await_within(
        sqlx::query_as("SELECT entity_type, entity_id, actor, detail FROM audit_logs WHERE action = 'inject' ORDER BY id")
            .fetch_all(&f.pool),
        WAIT_CAP,
    ).await.unwrap();
    assert_eq!(
        recovered,
        [(
            "channel".into(),
            CHANNEL.to_string(),
            Some("api:server-admin".into()),
            json!({"channel_id": CHANNEL.to_string(), "outcome": "post_attempted"}),
        )],
    );
    f.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn imessage_start_echoes_one_input_notice_line_pg() {
    for (channel, busy, explicit_null) in [
        (7_811_301, false, false),
        (7_811_302, true, false),
        (7_811_303, false, true),
    ] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let f = Fixture::new(channel, false).await;
        let active = if busy {
            use crate::services::turn_orchestrator::ActiveTurnKind;
            Some(claim_kinded(&f.shared, channel, ActiveTurnKind::UserOrAgent).await)
        } else {
            None
        };
        let mut request = json!({"prompt":ENVELOPE,"source":"imessage"});
        if explicit_null {
            request["dm_user_id"] = Value::Null;
        }
        let (status, body) = f.call("turn/start", &request, false).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "accepted", "{body}");
        assert!(
            crate::services::discord::input_owner_installed_for_test(
                &crate::services::discord::input_mailbox_for_test(&f.shared, channel)
            )
            .await
            .unwrap()
        );
        assert_eq!(f.enqueue.load(Ordering::SeqCst), 1);
        assert_eq!(f.dm_creations.load(Ordering::SeqCst), 0);
        f.one("-# ⌨️ tui direct input\n```\n시험: 요청 본문\n```")
            .await;
        drop(active);
        f.close().await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn imessage_start_rejects_nonnull_dm_user_id_without_effects_pg() {
    use crate::services::discord::{
        health::queue_texts, input_mailbox_for_test, input_owner_installed_for_test,
        input_queue_path_for_test,
    };

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let f = Fixture::new(7_811_305, false).await;
    let mailbox = input_mailbox_for_test(&f.shared, f.channel);
    assert_eq!(input_owner_installed_for_test(&mailbox).await, Ok(false));
    let reject = async |request: Value, error: &str| {
        let response = f
            .request_with_probe("turn/start", &request, false, false)
            .await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let raw = String::from_utf8_lossy(&bytes);
        assert_eq!(status, StatusCode::BAD_REQUEST, "{request}: {raw}");
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).ok(),
            Some(json!({"ok":false,"error":error})),
            "{request}: {raw}"
        );
    };
    let target = f.channel.to_string();
    for recipient in [
        json!("100000000000000001"),
        json!(""),
        json!("  "),
        json!(200),
        json!(false),
        json!([]),
        json!({}),
    ] {
        for (provider, channel) in [
            (None, None),
            (Some("claude"), None),
            (None, Some(target.as_str())),
            (Some("claude"), Some(target.as_str())),
            (Some("codex"), Some("unbound-channel")),
        ] {
            let mut request = json!({"prompt":ENVELOPE,"source":"imessage","dm_user_id":recipient});
            if let Some(provider) = provider {
                request["provider"] = json!(provider);
            }
            if let Some(channel) = channel {
                request["channel_id"] = json!(channel);
            }
            reject(request, "unsupported dm_user_id").await;
        }
    }
    reject(
        json!({"prompt":"  ","source":"imessage","dm_user_id":"100000000000000001"}),
        "prompt is required",
    )
    .await;

    assert_eq!(input_owner_installed_for_test(&mailbox).await, Ok(false));
    let channels = [f.channel, f.channel + 1000];
    for channel in channels {
        assert!(queue_texts(&f.shared, channel).await.is_empty());
        assert!(
            !input_queue_path_for_test(&f.shared, channel)
                .try_exists()
                .unwrap()
        );
    }
    assert_eq!(f.dm_creations.load(Ordering::SeqCst), 0);
    assert_eq!(f.discord_posts.load(Ordering::SeqCst), 0);
    assert_eq!(f.enqueue.load(Ordering::SeqCst), 0);
    assert!(f.notices().await.is_empty());
    f.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn imessage_start_refused_without_a_host_echoes_nothing_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::new(7_811_304, true).await;
    let request = json!({"prompt":ENVELOPE,"source":"imessage","origin_id":"busy-notice"});
    let (status, body) = f.call("turn/start", &request, false).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["status"], "invalid_target", "{body}");
    assert!(f.notices().await.is_empty());
    assert!(
        crate::services::discord::health::queue_texts(&f.shared, f.channel)
            .await
            .is_empty()
    );
    assert_eq!(f.dm_creations.load(Ordering::SeqCst), 0);
    assert_eq!(f.discord_posts.load(Ordering::SeqCst), 0);
    f.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn imessage_deliver_unconfirmed_still_echoes_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::new(7_811_308, true).await;
    let line = super::imessage_input_notice::notice_line(Some("imessage"), ENVELOPE);
    let unconfirmed = Ok(
        crate::services::discord::health::HumanInputDelivery::Unconfirmed {
            turn_id: None,
            detail: "not_observed".into(),
        },
    );
    let result = super::imessage_input_notice::delivered(
        &f.pool,
        f.channel,
        "unconfirmed-notice",
        line.as_deref(),
        unconfirmed.clone(),
    )
    .await;
    assert_eq!(result, unconfirmed);
    f.one("-# ⌨️ tui direct input\n```\n시험: 요청 본문\n```")
        .await;
    f.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn imessage_handoff_echoes_one_input_notice_line_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::new(7_811_310, false).await;
    let (status, body) = f
        .call(
            "handoff",
            &json!({"from_agent_id":"imessage-sender", "prompt":ENVELOPE,"source":"imessage"}),
            false,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channel_id"], f.channel.to_string());
    assert_eq!(body["status"], "accepted");
    f.one("-# ⌨️ tui direct input\n```\n시험: 요청 본문\n```")
        .await;
    f.close().await;
}

type BackendResult = Result<
    crate::services::discord::health::HumanInputDelivery,
    crate::services::discord::health::HumanInputError,
>;
tokio::task_local! {
    static BACKEND_RESULTS: Arc<std::sync::Mutex<Vec<BackendResult>>>;
}

pub(super) fn record_delivery_for_test(result: &BackendResult) {
    let _ = BACKEND_RESULTS.try_with(|results| results.lock().unwrap().push(result.clone()));
}

#[tokio::test(flavor = "current_thread")]
async fn imessage_echo_enqueue_failure_preserves_result_pg() {
    use crate::services::discord::health::HumanInputDelivery;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::new(7_811_315, false).await;
    sqlx::raw_sql("CREATE FUNCTION reject_imessage_notice() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN IF NEW.source = 'imessage_input_notice' THEN RAISE EXCEPTION 'forced echo INSERT failure'; END IF;
        RETURN NEW; END; $$;
        CREATE TRIGGER reject_imessage_notice BEFORE INSERT ON message_outbox
        FOR EACH ROW EXECUTE FUNCTION reject_imessage_notice();")
        .execute(&f.pool).await.unwrap();
    crate::services::message_outbox::enqueue_outbox_pg(
        &f.pool,
        crate::services::message_outbox::OutboxMessage {
            target: "channel:1",
            content: "other producer",
            bot: "notify",
            source: "system",
            reason_code: None,
            session_key: None,
        },
    )
    .await
    .unwrap();
    let results = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (status, body) = BACKEND_RESULTS
        .scope(
            results.clone(),
            f.call(
                "turn/deliver",
                &input(ENVELOPE, Some("enqueue-failure-origin")),
                true,
            ),
        )
        .await;
    let actual = results.lock().unwrap().clone();
    assert_eq!(actual.len(), 1);
    let HumanInputDelivery::Queued {
        turn_id,
        reason,
        inject_veto,
    } = actual[0].clone().unwrap()
    else {
        panic!("real owner accepted a queued request: {actual:?}");
    };
    assert!(inject_veto.is_none());
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"ok":true,"channel_id":f.channel.to_string(),"delivery":"queued",
        "turn_id":turn_id,"reason":reason})
    );
    assert_eq!(f.backend.load(Ordering::SeqCst), 1);
    assert_eq!(f.enqueue.load(Ordering::SeqCst), 1);
    assert!(f.notices().await.is_empty());
    f.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn imessage_owner_origin_conflict_echoes_nothing_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::new(7_811_326, false).await;
    let request = input(ENVELOPE, Some("owner-ticket-conflict"));
    assert_eq!(
        f.call("turn/deliver", &request, false).await.0,
        StatusCode::OK
    );
    f.one("-# ⌨️ tui direct input\n```\n시험: 요청 본문\n```")
        .await;
    let before = f.notices().await;
    let changed = input(
        &ENVELOPE.replace("요청 본문", "다른 본문"),
        Some("owner-ticket-conflict"),
    );
    let (status, body) = f.call("turn/deliver", &changed, false).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "origin_conflict", "{body}");
    assert_eq!(f.backend.load(Ordering::SeqCst), 1);
    assert_eq!(f.notices().await, before);
    let replies: i64 = sqlx::query_scalar("SELECT count(*) FROM imsg_reply_actions")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(replies, 0);
    assert_eq!(f.enqueue.load(Ordering::SeqCst), 1);
    f.close().await;
}

tokio::task_local! {
    static LEGACY_PREPARE_PAUSE: (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);
}

pub(super) async fn before_legacy_prepare() {
    if let Ok((entered, release)) = LEGACY_PREPARE_PAUSE.try_with(Clone::clone) {
        entered.notify_one();
        release.notified().await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn imessage_deliver_concurrent_origin_has_one_backend_and_enqueue_pg() {
    for (obligations, channel) in [(true, 7_811_319), (false, 7_811_320)] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let f = Fixture::new(channel, false).await;
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let request = input(ENVELOPE, Some("concurrent-origin"));
        let probe = DeliveryProbe {
            calls: f.backend.clone(),
            entered: Some(entered.clone()),
            release: Some(release.clone()),
        };
        let winner = DELIVERY_PROBE_FOR_TEST.scope(
            probe,
            f.call_with_probe("turn/deliver", &request, obligations, true),
        );
        let loser = async {
            tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
                .await
                .unwrap();
            let answer = f.call("turn/deliver", &request, obligations).await;
            assert_eq!(answer.0, StatusCode::ACCEPTED, "{}", answer.1);
            assert_eq!(answer.1["error"], "admission_pending");
            assert_eq!(f.enqueue.load(Ordering::SeqCst), 0);
            release.notify_one();
        };
        let (winner, ()) = tokio::join!(winner, loser);
        assert_eq!(winner.0, StatusCode::OK, "{}", winner.1);
        assert_eq!(f.call("turn/deliver", &request, obligations).await, winner);
        assert_eq!(f.backend.load(Ordering::SeqCst), 1);
        assert_eq!(f.enqueue.load(Ordering::SeqCst), 1);
        f.one("-# ⌨️ tui direct input\n```\n시험: 요청 본문\n```")
            .await;
        f.close().await;
    }
}

/// A request body cannot name the Decision source. Start, deliver and handoff refuse it
/// before any backend, so nothing is admitted; the same handoff under another source is accepted.
#[tokio::test(flavor = "current_thread")]
async fn decision_source_in_a_request_body_reaches_no_backend_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::new(7_811_340, false).await;
    const DECISION_ORIGIN: &str = "decision:7b0c8a52-3f0e-4c57-9a4e-0d0a5b6c7d8e";
    let forged = json!({"human_input": {"source": "decision", "origin_id": DECISION_ORIGIN}});
    let refused = [
        (
            "handoff",
            json!({"from_agent_id":"imessage-sender","prompt":"p","source":"decision"}),
        ),
        (
            "handoff",
            json!({"from_agent_id":"imessage-sender","prompt":"p","metadata":forged}),
        ),
        ("turn/start", json!({"prompt":"p","source":"decision"})),
        (
            "turn/start",
            json!({"prompt":"p","source":"external","metadata":forged}),
        ),
        (
            "turn/deliver",
            json!({"text":"p","author_discord_user_id":"200","source":"decision"}),
        ),
        // The same origin named at the top level is stored in the same metadata field.
        (
            "turn/start",
            json!({"prompt":"p","source":"external","origin_id":DECISION_ORIGIN}),
        ),
        (
            "turn/deliver",
            json!({"text":"p","author_discord_user_id":"200","source":"external",
                "origin_id":DECISION_ORIGIN}),
        ),
    ];
    let mailbox = crate::services::discord::input_mailbox_for_test(&f.shared, f.channel);
    let before = crate::services::discord::input_owner_installed_for_test(&mailbox).await;
    for (route, body) in refused {
        let (status, answer) = f.call(route, &body, false).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{route} {body}: {answer}");
        assert_eq!(answer["error"], "decision_source_not_allowed", "{route}");
    }
    let installed = crate::services::discord::input_owner_installed_for_test(&mailbox).await;
    assert_eq!(installed, before, "no refused request reached the owner");
    assert_eq!(
        f.backend.load(Ordering::SeqCst) + f.enqueue.load(Ordering::SeqCst),
        0
    );
    let body = json!({"from_agent_id":"imessage-sender","prompt":"p","source":"external"});
    let (status, answer) = f.call("handoff", &body, false).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let installed = crate::services::discord::input_owner_installed_for_test(&mailbox).await;
    assert_eq!(installed, Ok(true));
    f.close().await;
}
