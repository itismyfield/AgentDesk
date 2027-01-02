use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use super::{attach_routine, patch_routine};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::server::routes::AppState;
use crate::server::routes::api_transport_tests::pg_route_state;
use crate::services::routines::store::{NewRoutine, RoutineStore};

async fn rows(pool: &sqlx::PgPool) -> Vec<Value> {
    sqlx::query_scalar("SELECT to_jsonb(r) FROM routines r ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn routine_post_prompt_defaults_preserves_and_updates_over_http_pg() {
    let scripts = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let app = conditional_router(conditional_state(pool.clone(), scripts.path()));
    let peer = "100.64.0.1:1";
    let path = "/api/routines";

    let (status, _, _) = conditional_request(
        &app,
        "POST",
        path,
        peer,
        r#"{"script_ref":"daily.js","post_prompt":null}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(rows(&pool).await.is_empty());

    for (request, expected) in [
        (r#"{"script_ref":"daily.js"}"#, true),
        (r#"{"script_ref":"quiet.js","post_prompt":false}"#, false),
    ] {
        let (status, _, created) = conditional_request(&app, "POST", path, peer, request).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["routine"]["post_prompt"], expected);
        let id = created["routine"]["id"].as_str().unwrap();
        let detail = format!("{path}/{id}");
        let (status, _, preserved) =
            conditional_request(&app, "PATCH", &detail, peer, r#"{"name":"Renamed"}"#).await;
        assert_eq!(status, StatusCode::OK, "{preserved}");
        assert_eq!(preserved["routine"]["post_prompt"], expected);

        let (status, _, refused) =
            conditional_request(&app, "PATCH", &detail, peer, r#"{"post_prompt":null}"#).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
        let assert_listed = async |expected: bool| {
            let (status, _, listed) = conditional_request(&app, "GET", path, peer, "").await;
            assert_eq!(status, StatusCode::OK, "{listed}");
            let row = listed["routines"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            assert_eq!(row["post_prompt"], expected);
        };
        assert_listed(expected).await;

        let update = json!({"post_prompt": !expected}).to_string();
        let (status, _, patched) = conditional_request(&app, "PATCH", &detail, peer, &update).await;
        assert_eq!(status, StatusCode::OK, "{patched}");
        assert_eq!(patched["routine"]["post_prompt"], !expected);
        assert_listed(!expected).await;
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_source_message_is_pinned_for_channel_and_thread_input_pg() {
    use crate::ke_routines_tests::assert_source_handoff;

    let scripts = tempfile::tempdir().unwrap();
    let dir = scripts.path();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_cc) VALUES ('source-agent','source','claude','6551001'), ('different-agent','other','claude','6551002')")
        .execute(&pool).await.unwrap();
    let state = conditional_state(pool.clone(), dir);
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let path = "/api/routines";
    let peer = "100.64.0.1:1";
    let source = "https://discord.com/channels/1234/6551001/17";
    let replacement = "https://discord.com/channels/1234/6551001/18";
    let call = async |method: &str, endpoint: &str, body: Value, expected: u16| {
        let (status, _, response) =
            conditional_request(&app, method, endpoint, peer, &body.to_string()).await;
        assert_eq!(status.as_u16(), expected, "{method} {endpoint}: {response}");
        response
    };
    let request = |url: &str, mode: &str| {
        json!({
            "agent_id":"source-agent", "script_ref":"input.js", "execution_mode":mode,
            "requester_channel_id":"6551001", "source_message_url":url, "post_prompt":mode == "thread"
        })
    };
    for bad in [
        "http://discord.com/channels/1234/6551001/17",
        "https://discord.com/channels/1234/6551001/17 run this",
        "https://discord.com.example/channels/1234/6551001/17",
        "https://discord.com/channels/1234/6551001/17\nnext",
        "https://discord.com/channels/1234/6551001/18446744073709551616",
        "https://discord.com/channels/1234/6551001/0",
        "https://discord.com/channels/1234/06551001/17",
        "https://discord.com/channels/1234/@me/17",
        "https://discord.com/channels/1234/6551001/17?x=1",
        "https://discord.com/channels/1234/6551002/17",
    ] {
        call("POST", path, request(bad, "channel"), 422).await;
    }
    assert!(rows(&pool).await.is_empty());
    for (mode, thread) in [("channel", false), ("thread", true)] {
        let created = call("POST", path, request(source, mode), 201).await;
        let id = created["routine"]["id"].as_str().unwrap();
        let detail = format!("{path}/{id}");
        assert_eq!(created["routine"]["source_message_url"], source);
        let listed = async |expected: Value| {
            let result = call("GET", path, Value::Null, 200).await;
            let item = result["routines"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["id"] == id)
                .unwrap();
            assert_eq!(item.get("source_message_url"), Some(&expected));
        };
        listed(json!(source)).await;
        let patch = async |body, status| call("PATCH", &detail, body, status).await;
        let saved = patch(json!({"name":"renamed"}), 200).await;
        assert_eq!(saved["routine"]["source_message_url"], source);
        patch(
            json!({"source_message_url":"https://other.invalid/17"}),
            422,
        )
        .await;
        patch(json!({"agent_id":"different-agent"}), 409).await;
        let claimed = store.claim_run_now(id).await.unwrap().unwrap();
        patch(json!({"source_message_url":replacement}), 200).await;
        listed(json!(replacement)).await;
        let recovered =
            super::helpers::routine_store(&conditional_state(pool.clone(), dir)).unwrap();
        assert_source_handoff(&recovered, claimed, dir, thread, Some(source)).await;

        patch(json!({"source_message_url":null}), 200).await;
        listed(Value::Null).await;
        let legacy = store.claim_run_now(id).await.unwrap().unwrap();
        assert_source_handoff(&store, legacy, dir, thread, None).await;
    }
    pool.close().await;
    db.drop().await;
}

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, header},
};
use std::{net::SocketAddr, path::Path as FsPath, sync::Arc};
use tower::ServiceExt;

use crate::services::routines::RoutineScriptLoader;
use crate::services::routines::test_support::{elapse_start_retry, run_due_tick};
use crate::test_support::wait::{WAIT_CAP, await_within};

fn conditional_state(pool: sqlx::PgPool, dir: &FsPath) -> AppState {
    let mut state = pg_route_state(pool, None);
    state.cluster_instance_id = Some("routine-instance".into());
    let config = Arc::make_mut(&mut state.config);
    config.routines.enabled = true;
    config.routines.dir = dir.into();
    config.routines.additional_dirs.clear();
    config.routines.max_consecutive_failures = 0;
    state
}

fn conditional_router(state: AppState) -> Router {
    use super::super::domains::{ops, runtime};
    let routes = ops::router(state.clone()).merge(runtime::router(state.clone()));
    Router::new().nest("/api", routes.with_state(state))
}

use crate::services::routines::discord_port::{
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget, RoutineNotice,
    RoutineTurnStartOutcome, RoutineTurnStartRequest, RoutineTurnStartStatus,
};
use futures::future::BoxFuture;
use poise::serenity_prelude::Http;

const PROMPT_CLAUDE: u64 = 8484061;
const PROMPT_AGY: u64 = 8484062;
const PROMPT_THREAD: u64 = 8484072;

struct PromptInputProbe {
    http: Arc<Http>,
    route: (&'static str, u64, bool),
    starts: std::sync::Mutex<Vec<RoutineTurnStartRequest>>,
    notices: std::sync::Mutex<Vec<u64>>,
    payloads: std::sync::Mutex<Vec<RoutineNotice>>,
}

impl PromptInputProbe {
    fn new(http: Arc<Http>, route: (&'static str, u64, bool)) -> Self {
        Self {
            http,
            route,
            starts: Default::default(),
            notices: Default::default(),
            payloads: Default::default(),
        }
    }
}

impl RoutineBotHttpPort for PromptInputProbe {
    fn resolve<'a>(&'a self, _: &'a str, _: u64) -> BoxFuture<'a, RoutineBotHttpResult> {
        Box::pin(async {
            Ok(crate::services::chat::routine_delivery::routine_http_target(self.http.clone()))
        })
    }
    fn input_target<'a>(
        &'a self,
        provider: &'a str,
        parent: u64,
        thread: bool,
    ) -> BoxFuture<'a, anyhow::Result<RoutineInputTarget>> {
        Box::pin(async move {
            assert_eq!((provider, parent, thread), self.route);
            Ok(crate::services::chat::routine_delivery::routine_http_target(self.http.clone()))
        })
    }
    fn post_notice<'a>(
        &'a self,
        _: &'a RoutineInputTarget,
        channel: u64,
        notice: RoutineNotice,
    ) -> BoxFuture<'a, anyhow::Result<u64>> {
        Box::pin(async move {
            let mut notices = self.notices.lock().unwrap();
            notices.push(channel);
            self.payloads.lock().unwrap().push(notice);
            Ok(8484080 + notices.len() as u64)
        })
    }
    fn start_agent_turn<'a>(
        &'a self,
        _: &'a RoutineInputTarget,
        request: RoutineTurnStartRequest,
    ) -> BoxFuture<'a, anyhow::Result<RoutineTurnStartOutcome>> {
        Box::pin(async move {
            request.admission.check().await?;
            self.starts.lock().unwrap().push(request);
            Ok(RoutineTurnStartOutcome {
                turn_id: "prompt-test-turn".into(),
                status: RoutineTurnStartStatus::Accepted,
            })
        })
    }
    fn previous_input<'a>(
        &'a self,
        _: &'a sqlx::PgPool,
        provider: &'a str,
        channel: u64,
        origin: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<bool>> {
        Box::pin(async move {
            Ok(self.starts.lock().unwrap().iter().any(|request| {
                request.provider == provider
                    && request.channel_id == channel
                    && request.origin_id == origin
            }))
        })
    }
}

async fn prompt_agent(pool: &sqlx::PgPool) {
    sqlx::query("INSERT INTO agents (id,name,provider,discord_channel_cc,provider_channels) VALUES ('prompt-agent','Prompt Agent','claude',$1,$2)")
        .bind(PROMPT_CLAUDE.to_string())
        .bind(json!({"antigravity":PROMPT_AGY.to_string()}))
        .execute(pool).await.unwrap();
}

async fn prompt_request(app: &Router, body: &Value) -> (StatusCode, Value) {
    let (status, _, response) = conditional_request(
        app,
        "POST",
        "/api/routines",
        "100.64.0.1:1",
        &body.to_string(),
    )
    .await;
    (status, response)
}

#[tokio::test]
async fn thread_reminder_controls_logs_and_short_notice_stay_with_requester_pg() {
    use crate::services::channel_roles::config_projection::remember_thread_parent;
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
    use crate::services::provider::CancelToken;
    let dir = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let mut state = conditional_state(pool.clone(), dir.path());
    let registry = crate::services::chat::outbound::registry::new_registry();
    let shared = make_shared_data_for_tests();
    shared.settings.write().await.allowed_bot_ids.push(8484188);
    registry.register("claude".into(), shared.clone()).await;
    crate::services::chat::outbound::bot_http::clients(&registry)
        .register_http("claude".into(), Arc::new(Http::new("test")))
        .await;
    let (mailboxes, _) = shared.queue_fixture_parts();
    for id in [8484181u64, 8484182, PROMPT_CLAUDE] {
        if id != PROMPT_CLAUDE {
            remember_thread_parent(id.into(), PROMPT_CLAUDE.into());
        }
        assert!(
            mailboxes
                .handle(id.into())
                .try_start_turn(Arc::new(CancelToken::new()), 8484188u64.into(), id.into())
                .await
        );
    }
    state.health_registry = Some(Arc::new(registry));
    let store = super::helpers::routine_store(&state).unwrap();
    let logger = super::helpers::routine_discord_logger(&state)
        .unwrap()
        .with_failure_threshold(3);
    let app = conditional_router(state);
    let register = async |channel: &str| {
        let body = json!({"agent_id":"prompt-agent","requester_channel_id":channel,
            "prompt":"stretch now","next_due_at":chrono::Utc::now()-chrono::Duration::seconds(1)});
        let (status, created) = prompt_request(&app, &body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        created["routine"]["id"].as_str().unwrap().to_owned()
    };
    let loader = RoutineScriptLoader::new().unwrap();
    let first = register(&PROMPT_CLAUDE.to_string()).await;
    for _ in 0..4 {
        let (_, runs) = run_due_tick(&store, &loader, None, Some(&logger), 1, false)
            .await
            .unwrap();
        assert_eq!(runs[0].status, "failed");
        elapse_start_retry(&pool, &first).await;
    }
    let notices = async || -> Vec<String> {
        sqlx::query_scalar("SELECT content FROM message_outbox WHERE source='routine-runtime'")
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    let cards = notices().await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(
        cards[0].starts_with("### 알림\n실행에 실패했어요.\n") && !cards[0].contains("stretch now")
    );
    let port = PromptInputProbe::new(
        Arc::new(Http::new("test")),
        ("claude", PROMPT_CLAUDE, false),
    );
    sqlx::query("UPDATE routines SET next_due_at=NOW() WHERE id=$1")
        .bind(&first)
        .execute(&pool)
        .await
        .unwrap();
    run_due_tick(&store, &loader, Some(&port), None, 1, false)
        .await
        .unwrap();
    assert_eq!(port.starts.lock().unwrap()[0].prompt, "stretch now");

    let id = register("8484181").await;
    let change = async |verb: &str, caller: u64| {
        let path =
            format!("/api/routines/{id}/{verb}?agent_id=prompt-agent&caller_channel_id={caller}");
        conditional_request(&app, "POST", &path, "127.0.0.1:1", "{}")
            .await
            .0
    };
    let own = "/api/routines?agent_id=prompt-agent&caller_channel_id=8484181";
    let (_, _, mine) = conditional_request(&app, "GET", own, "127.0.0.1:1", "").await;
    let sibling = "/api/routines?agent_id=prompt-agent&caller_channel_id=8484182";
    let (status, _, other) = conditional_request(&app, "GET", sibling, "127.0.0.1:1", "").await;
    assert_eq!(status, StatusCode::OK);
    let parent = change("detach", PROMPT_CLAUDE).await;
    let denied = change("pause", 8484182).await;
    assert_eq!(change("pause", 8484181).await, StatusCode::OK);
    let paused = store.get_routine(&id).await.unwrap().unwrap();
    assert!(paused.status == "paused" && paused.next_due_at.is_some());
    assert!(
        notices()
            .await
            .iter()
            .any(|card| card.ends_with("이 채널에 다시 켜 달라고 쓰면 돼요."))
    );
    let resume = format!("/api/routines/{id}/resume");
    assert_eq!(
        conditional_request(&app, "POST", &resume, "127.0.0.1:1", "{}")
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(change("detach", 8484181).await, StatusCode::OK);
    let gone = store.get_routine(&id).await.unwrap().unwrap();
    assert!(gone.status == "detached" && gone.next_due_at.is_none());
    let failed_id = register("8484181").await;
    for _ in 0..4 {
        let (_, failed) = run_due_tick(&store, &loader, None, Some(&logger), 1, false)
            .await
            .unwrap();
        assert_eq!(failed[0].status, "failed");
        elapse_start_retry(&pool, &failed_id).await;
    }
    let path =
        format!("/api/routines/{failed_id}/detach?agent_id=prompt-agent&caller_channel_id=8484182");
    let refused = conditional_request(&app, "POST", &path, "127.0.0.1:1", "")
        .await
        .0;
    let logs: Vec<(String, String)> = sqlx::query_as(
        "SELECT target,reason_code FROM message_outbox WHERE source='routine-runtime' ORDER BY id OFFSET 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let expected = [
        "attached",
        "paused",
        "resumed",
        "detached",
        "attached",
        "run_attention",
    ];
    assert_eq!(mine["routines"].as_array().unwrap().len(), 1);
    assert_eq!(mine["routines"][0]["id"], id);
    assert_eq!(other["routines"], json!([]));
    assert_eq!(parent, StatusCode::FORBIDDEN);
    assert_eq!(denied, StatusCode::NOT_FOUND);
    assert_eq!(refused, StatusCode::CONFLICT);
    assert_eq!(
        logs,
        expected.map(|e| (String::from("channel:8484181"), format!("routine_{e}")))
    );
    {
        let notices = port.payloads.lock().unwrap();
        let [RoutineNotice::Card(card)] = notices.as_slice() else {
            panic!("expected one reminder card");
        };
        assert_eq!(card.name, "알림");
        assert!(card.description.is_none() && card.detection.is_none());
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn bot_can_pause_in_channel_and_owner_can_resume_failure_only_there_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
    use crate::services::provider::CancelToken;
    use crate::services::turn_orchestrator::QueuePersistenceContext;

    let dir = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let mut state = conditional_state(pool.clone(), dir.path());
    let shared = make_shared_data_for_tests();
    let (bot, owner) = (8484194u64, 8484195u64);
    shared.settings.write().await.allowed_bot_ids.push(bot);
    shared.settings.write().await.owner_user_id = Some(owner);
    let registry = crate::services::chat::outbound::registry::new_registry();
    registry.register("claude".into(), shared.clone()).await;
    state.health_registry = Some(Arc::new(registry));
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let body = json!({"agent_id":"prompt-agent","requester_channel_id":PROMPT_CLAUDE.to_string(),
        "prompt":"stretch now","next_due_at":chrono::Utc::now()});
    let (status, created) = prompt_request(&app, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["routine"]["id"].as_str().unwrap();
    let (mailboxes, token) = shared.queue_fixture_parts();
    let start = async |channel: u64, user: u64, message: u64| {
        assert!(
            mailboxes
                .handle(channel.into())
                .try_start_turn(Arc::new(CancelToken::new()), user.into(), message.into())
                .await
        );
    };
    let request = async |channel: u64, verb: &str, body: &str| {
        let (method, suffix) = if verb == "list" {
            ("GET", String::new())
        } else {
            ("POST", format!("/{id}/{verb}"))
        };
        let path =
            format!("/api/routines{suffix}?agent_id=prompt-agent&caller_channel_id={channel}");
        conditional_request(&app, method, &path, "127.0.0.1:1", body).await
    };
    let call = async |channel: u64, verb: &str| request(channel, verb, "{}").await;
    start(PROMPT_CLAUDE, bot, 111).await;
    let (status, _, list) = call(PROMPT_CLAUDE, "list").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["routines"][0]["id"], id);
    assert_eq!(call(PROMPT_CLAUDE, "pause").await.0, StatusCode::OK);
    assert_eq!(call(PROMPT_CLAUDE, "detach").await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(PROMPT_CLAUDE, "resume").await.0, StatusCode::OK);
    mailboxes
        .handle(PROMPT_CLAUDE.into())
        .finish_turn(QueuePersistenceContext::new(
            &ProviderKind::Claude,
            token,
            None,
        ))
        .await;
    let loader = RoutineScriptLoader::new().unwrap();
    for attempt in 0..4 {
        if attempt > 0 {
            elapse_start_retry(&pool, id).await;
        }
        let (_, runs) = run_due_tick(&store, &loader, None, None, 1, true)
            .await
            .unwrap();
        assert_eq!(runs[0].status, "failed");
    }
    let next = json!({"next_due_at":chrono::Utc::now() + chrono::Duration::hours(1)}).to_string();
    start(PROMPT_AGY, owner, 112).await;
    let (status, _, other) = call(PROMPT_AGY, "list").await;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(other["routines"], json!([]));
    assert_eq!(
        request(PROMPT_AGY, "resume", &next).await.0,
        StatusCode::NOT_FOUND
    );
    start(PROMPT_CLAUDE, owner, 113).await;
    let (_, _, mine) = call(PROMPT_CLAUDE, "list").await;
    assert_eq!(mine["routines"][0]["id"], id);
    assert_eq!(mine["routines"][0]["pause_reason"], "failure");
    assert_eq!(
        request(PROMPT_CLAUDE, "resume", &next).await.0,
        StatusCode::OK
    );
    let (_, _, resumed) = call(PROMPT_CLAUDE, "list").await;
    assert_eq!(resumed["routines"][0]["status"], "enabled");
    assert!(resumed["routines"][0]["next_due_at"].is_string());
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn another_user_cannot_pause_or_detach_a_reminder_in_the_same_thread_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::channel_roles::config_projection::remember_thread_parent;
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
    use crate::services::provider::CancelToken;
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    let dir = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let mut state = conditional_state(pool.clone(), dir.path());
    let shared = make_shared_data_for_tests();
    let registry = crate::services::chat::outbound::registry::new_registry();
    registry.register("claude".into(), shared.clone()).await;
    state.health_registry = Some(Arc::new(registry));
    let app = conditional_router(state);
    let thread = 8484190u64;
    remember_thread_parent(thread.into(), PROMPT_CLAUDE.into());
    let (mailboxes, token) = shared.queue_fixture_parts();
    let mailbox = mailboxes.handle(thread.into());
    let start = async |user: u64, message: u64| {
        assert!(
            mailbox
                .try_start_turn(Arc::new(CancelToken::new()), user.into(), message.into())
                .await
        );
    };

    let body = json!({"agent_id":"prompt-agent","requester_channel_id":thread.to_string(),
        "prompt":"private","next_due_at":chrono::Utc::now()+chrono::Duration::hours(1)});
    let mut outside = body.clone();
    outside["prompt"] = json!("outside turn");
    let (status, unowned) = prompt_request(&app, &outside).await;
    assert_eq!(status, StatusCode::CREATED, "{unowned}");
    let unowned = unowned["routine"]["id"].as_str().unwrap();
    start(8484191, 101).await;
    let (status, created) = prompt_request(&app, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["routine"]["id"].as_str().unwrap();
    let scope = format!("?agent_id=prompt-agent&caller_channel_id={thread}");
    let change = async |id: &str, verb: &str| {
        let path = format!("/api/routines/{id}/{verb}{scope}");
        conditional_request(&app, "POST", &path, "127.0.0.1:1", "{}")
            .await
            .0
    };
    let finish = async || {
        mailbox
            .finish_turn(QueuePersistenceContext::new(
                &ProviderKind::Claude,
                token,
                None,
            ))
            .await;
    };
    finish().await;
    start(8484192, 102).await;
    let (status, _, list) = conditional_request(
        &app,
        "GET",
        &format!("/api/routines{scope}"),
        "127.0.0.1:1",
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["routines"], json!([]));
    assert_eq!(change(id, "pause").await, StatusCode::NOT_FOUND);
    assert_eq!(change(id, "detach").await, StatusCode::CONFLICT);
    finish().await;
    shared.settings.write().await.owner_user_id = Some(8484193);
    start(8484193, 103).await;
    let (_, _, visible) = conditional_request(
        &app,
        "GET",
        &format!("/api/routines{scope}"),
        "127.0.0.1:1",
        "",
    )
    .await;
    assert_eq!(
        visible["routines"].as_array().unwrap().len(),
        1,
        "{visible}"
    );
    assert_eq!(visible["routines"][0]["id"], unowned);
    assert_eq!(change(unowned, "pause").await, StatusCode::OK);
    finish().await;
    start(8484191, 104).await;
    assert_eq!(change(unowned, "resume").await, StatusCode::NOT_FOUND);
    let (_, _, owner) = conditional_request(
        &app,
        "GET",
        &format!("/api/routines{scope}"),
        "127.0.0.1:1",
        "",
    )
    .await;
    assert_eq!(owner["routines"][0]["id"], id);
    assert_eq!(owner["routines"][0]["status"], "enabled");
    assert_eq!(change(id, "pause").await, StatusCode::OK);
    assert_eq!(change(id, "resume").await, StatusCode::OK);
    assert_eq!(change(id, "detach").await, StatusCode::OK);
    finish().await;
    start(8484193, 105).await;
    assert_eq!(change(unowned, "resume").await, StatusCode::OK);
    assert_eq!(change(unowned, "detach").await, StatusCode::OK);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn next_routine_runs_before_previous_ticks_cooldown_pg() {
    use crate::services::cluster::node_registry::ClusterRuntime;
    use crate::test_support::wait::poll_within;
    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("once.js"),
        "agentdesk.routines.register({name:'once',tick(ctx){if(ctx.routine.name==='broken')throw new Error('failure');return {action:'complete'};}});",
    )
    .unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let mut state = conditional_state(pool.clone(), dir.path());
    let config = Arc::make_mut(&mut state.config);
    config.routines.startup_grace_secs = 0;
    config.routines.tick_interval_secs = 120;
    config.routines.failure_pause_auto_resume_secs = 0;
    crate::config_live_reload::install(config.clone());
    let worker = crate::server::routine_runtime::routine_execution_loop(
        Arc::new(pool.clone()),
        None,
        config.routines.clone(),
        120,
        ClusterRuntime::test_node("local", true),
    );
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let check = async {
        let other = json!({"agent_id":"prompt-agent","prompt":"pending owner","next_due_at":chrono::Utc::now()});
        assert_eq!(prompt_request(&app, &other).await.0, StatusCode::CREATED);
        let bad = json!({"name":"broken","script_ref":"once.js","execution_mode":"script","next_due_at":chrono::Utc::now()});
        let (status, created) = prompt_request(&app, &bad).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let broken = created["routine"]["id"].as_str().unwrap();
        for delay in [0, 1] {
            let due = chrono::Utc::now() + chrono::Duration::seconds(delay);
            let (status, created) = prompt_request(
                &app,
                &json!({"script_ref":"once.js","execution_mode":"script","next_due_at":due}),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{created}");
            let id = created["routine"]["id"].as_str().unwrap();
            poll_within(
                async || {
                    let attempts = store.list_runs(broken, 2).await.unwrap();
                    assert!(
                        attempts.len() <= 1,
                        "failed reminder ran twice before the next tick"
                    );
                    let runs = store.list_runs(id, 1).await.unwrap();
                    runs.first()
                        .filter(|run| run.status == "succeeded")
                        .map(|_| ())
                        .ok_or_else(|| format!("not run: {id}"))
                },
                std::time::Duration::from_secs(10),
                "due script",
            )
            .await
            .unwrap();
        }
        let attempts = store.list_runs(broken, 2).await.unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, "failed");
        assert!(
            store
                .get_routine(broken)
                .await
                .unwrap()
                .unwrap()
                .next_due_at
                .is_some()
        );
    };
    tokio::select! { _=worker=>panic!("worker exited"), _=check=>{} }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn prompt_only_schedules_and_delivers_one_shot_verbatim_pg() {
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    use chrono::{DateTime, Datelike, Duration, Timelike, Utc, Weekday};
    let dir = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let mut state = conditional_state(pool.clone(), dir.path());
    Arc::make_mut(&mut state.config).routines.default_timezone = "Asia/Seoul".into();
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let clock = || async {
        sqlx::query_scalar::<_, DateTime<Utc>>("SELECT NOW()")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let due = clock().await - Duration::minutes(1);
    let mut prompt = format!("  Review my notes\n{}\n", "한".repeat(2400));
    prompt.push_str(&" ".repeat(8192 - prompt.len()));
    let past =
        json!({"agent_id":"prompt-agent","prompt":prompt,"next_due_at":due - Duration::hours(3)});
    let sent = Utc::now();
    let (status, refused) = prompt_request(&app, &past).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    let error = refused["error"].as_str().unwrap();
    let (reason, time) = error.split_once("server time is ").unwrap();
    assert!(reason.contains("next_due_at") && reason.contains("already past"));
    assert!((sent..=Utc::now()).contains(&time.parse::<DateTime<Utc>>().unwrap()));
    let mut one_shot_id = None;
    for (schedule, once) in [
        (None, true),
        (Some("@every 2h"), true),
        (Some("@every 15m"), true),
        (Some("30 9 * * *"), false),
        (Some("30 9 * * 1-5"), false),
        (Some("30 9 1 * *"), false),
        (Some("@every 10m"), false),
    ] {
        let mut body = json!({"agent_id":"prompt-agent","prompt":prompt,"one_shot":once});
        if let Some(schedule) = schedule {
            body["schedule"] = json!(schedule);
        } else {
            body["next_due_at"] = json!(due);
        }
        let before = clock().await;
        let (status, created) = prompt_request(&app, &body).await;
        let after = clock().await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let routine = &created["routine"];
        let id = routine["id"].as_str().unwrap();
        assert_eq!(routine["name"], "Review my notes");
        assert_eq!(routine["script_ref"], "builtin/prompt");
        assert_eq!(routine["execution_mode"], "channel");
        assert_eq!(routine["one_shot"], once);
        assert_eq!(routine["schedule"], json!(schedule));
        assert!(routine["runner"].get("$adk").is_none());
        let stored: Value = sqlx::query_scalar("SELECT runner FROM routines WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(stored["$adk"]["check_input"]["prompt"], prompt);
        let actual: DateTime<Utc> = serde_json::from_value(routine["next_due_at"].clone()).unwrap();
        if let Some(schedule) = schedule {
            let expected = |now: DateTime<Utc>| {
                let second = now.with_nanosecond(0).unwrap();
                match schedule {
                    "@every 2h" => second + Duration::hours(2),
                    "@every 15m" => second + Duration::minutes(15),
                    "@every 10m" => second + Duration::minutes(10),
                    _ => now
                        .date_naive()
                        .iter_days()
                        .filter(|date| match schedule {
                            "30 9 * * *" => true,
                            "30 9 * * 1-5" => {
                                !matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
                            }
                            "30 9 1 * *" => date.day() == 1,
                            _ => unreachable!(),
                        })
                        .map(|date| date.and_hms_opt(0, 30, 0).unwrap().and_utc())
                        .find(|time| *time > now)
                        .unwrap(),
                }
            };
            let earliest = expected(before);
            let latest = expected(after);
            assert!(
                earliest <= actual && actual <= latest,
                "{schedule}: {actual}, {earliest}..={latest}"
            );
        } else {
            assert_eq!(actual, due);
            one_shot_id = Some(id.to_owned());
        }
    }
    let mut keyed = json!({"agent_id":"prompt-agent","prompt":prompt,"one_shot":true,
        "next_due_at":due + Duration::days(1),"origin_id":"menu-1"});
    let (status, first) = prompt_request(&app, &keyed).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let (_, again) = prompt_request(&app, &keyed).await;
    assert_eq!(again["routine"]["id"], first["routine"]["id"], "{again}");
    keyed["prompt"] = json!("Review other notes");
    let (status, refused) = prompt_request(&app, &keyed).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let id = one_shot_id.unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    let mock = MockDiscord::start().await;
    let port = PromptInputProbe::new(mock.http.clone(), ("claude", PROMPT_CLAUDE, false));
    let (count, outcomes) = run_due_tick(&store, &loader, Some(&port), None, 1, false)
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].routine_id, id);
    assert_eq!(outcomes[0].status, "succeeded");
    {
        let starts = port.starts.lock().unwrap();
        assert_eq!(starts.len(), 1);
        let input = &starts[0];
        assert_eq!(input.channel_id, PROMPT_CLAUDE);
        assert_eq!(input.parent_channel_id, PROMPT_CLAUDE);
        assert_eq!(input.provider, "claude");
        assert_eq!(input.prompt.as_bytes(), prompt.as_bytes());
        assert_eq!(input.origin_id, format!("routine:{id}:once"));
    }
    let done = store.get_routine(&id).await.unwrap().unwrap();
    assert_eq!(done.pause_reason.as_deref(), Some("completed"));
    assert!(done.next_due_at.is_none() && done.in_flight_run_id.is_none());
    assert!(store.claim_run_now(&id).await.unwrap().is_none());
    assert_eq!(port.starts.lock().unwrap().len(), 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn script_without_a_schedule_consumes_its_due_time_only_on_success_pg() {
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("once.js");
    let source = r#"agentdesk.routines.register({name:"once", tick(ctx) {
        const action = ctx.routine.name;
        return action === "agent" ? {action, prompt:"Review notes"} : {action};
    }});"#;
    std::fs::write(&script, source).unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(dir.path(), &script).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let state = conditional_state(pool.clone(), dir.path());
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    for name in ["agent", "complete", "skip"] {
        let body = json!({"name":name, "agent_id":"prompt-agent", "script_ref":"once.js",
            "execution_mode":"channel", "next_due_at":"2000-01-01T00:00:00Z"});
        let (status, created) = prompt_request(&app, &body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
    }
    let mock = MockDiscord::start().await;
    let port = PromptInputProbe::new(mock.http.clone(), ("claude", PROMPT_CLAUDE, false));
    let tick = || run_due_tick(&store, &loader, Some(&port), None, 3, false);
    let (_, first) = tick().await.unwrap();
    let mut statuses: Vec<_> = first.iter().map(|run| run.status.as_str()).collect();
    statuses.sort_unstable();
    assert_eq!(statuses, ["skipped", "succeeded", "succeeded"]);
    let (count, second) = tick().await.unwrap();
    assert_eq!(port.starts.lock().unwrap().len(), 1);
    assert_eq!(count, 1);
    assert_eq!(second[0].action, "skip");
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn stopped_run_now_verifies_the_cli_query_against_the_live_human_turn_pg() {
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("resume.js");
    std::fs::write(&script, r#"agentdesk.routines.register({name:"resume",metadata:{hook:true},tick(ctx){
        return ctx.routine.name==="done" ? {action:"complete"} : {action:"agent",prompt:"Review notes"};
    }});"#).unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(dir.path(), &script).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let boot = async |provider: &str| {
        let mut state = conditional_state(pool.clone(), dir.path());
        Arc::make_mut(&mut state.config).cluster.enabled = false;
        let registry = crate::services::chat::outbound::registry::new_registry();
        let mut shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider =
            crate::domain::provider::ProviderKind::from_str(provider).unwrap();
        registry.register(provider.into(), shared.clone()).await;
        let registry = Arc::new(registry);
        state.health_registry = Some(registry.clone());
        let store = super::helpers::routine_store(&state).unwrap();
        let app = conditional_router(state);
        (app, store, shared, registry)
    };
    let mock = MockDiscord::start().await;
    for (name, provider, channel, scheduled) in [
        ("hook", "claude", PROMPT_CLAUDE, false),
        ("daily", "claude", PROMPT_CLAUDE, true),
        ("daily-agy", "antigravity", PROMPT_AGY, true),
    ] {
        let port = PromptInputProbe::new(mock.http.clone(), (provider, channel, false));
        let mut body = json!({"name":name,"agent_id":"prompt-agent","provider":provider,"script_ref":"resume.js","hook":true,"execution_mode":"channel"});
        if scheduled {
            body["schedule"] = json!("@every 5m");
        }
        let (app, store, shared, registry) = boot(provider).await;
        let (status, created) = prompt_request(&app, &body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["routine"]["id"].as_str().unwrap();
        let run = store.claim_run_now(id).await.unwrap().unwrap();
        crate::services::routines::execute_claimed_script_run(
            &store,
            &loader,
            Some(&port),
            run,
            false,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        let origin = port.starts.lock().unwrap().pop().unwrap().origin_id;
        let until = RoutineStore::stopped_input(&pool, "Asia/Seoul", &origin, 7)
            .await
            .unwrap()
            .unwrap();
        drop((app, store, shared, registry));
        let (app, store, shared, registry) = boot(provider).await;
        let hook = created["hook"]["path"].as_str().unwrap();
        let (status, _, rejected) =
            conditional_request(&app, "POST", hook, "100.64.0.1:1", "{}").await;
        assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
        assert!(
            rejected.to_string().contains("사용자가 멈춘 일"),
            "{rejected}"
        );
        if !scheduled {
            continue;
        }
        let path = format!("/api/routines/{id}");
        let (status, _, updated) = conditional_request(
            &app,
            "PATCH",
            &path,
            "100.64.0.1:1",
            r#"{"name":"done","schedule":"@every 7m"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        let due = store
            .get_routine(id)
            .await
            .unwrap()
            .unwrap()
            .next_due_at
            .unwrap();
        assert!(due >= until && due < until + chrono::Duration::minutes(7));
        let guarded = app
            .clone()
            .oneshot(
                Request::post(format!(
                    "{path}/run-now?agent_id=prompt-agent&caller_channel_id={channel}"
                ))
                .header("x-agent-id", "prompt-agent")
                .header("x-agentdesk-restart-key", until.to_rfc3339())
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(guarded.status(), StatusCode::FORBIDDEN);
        let run_now = |agent: &'static str| {
            app.clone().oneshot(
                Request::post(format!(
                    "{path}/run-now?agent_id=prompt-agent&caller_channel_id={channel}"
                ))
                .header("x-agent-id", agent)
                .body(Body::from("{}"))
                .unwrap(),
            )
        };
        assert_eq!(
            run_now("prompt-agent").await.unwrap().status(),
            StatusCode::CONFLICT
        );
        let after_stop = (until - chrono::Duration::hours(24)).timestamp_millis() + 1;
        let snowflake = ((after_stop - 1_420_070_400_000) as u64) << 22;
        assert!(
            adk_chat::services::chat::mailbox_try_start_turn_kinded(
                &shared,
                channel.into(),
                Arc::new(crate::services::provider::CancelToken::new()),
                crate::domain::ids::UserId::new(7),
                crate::domain::ids::MessageId::new(snowflake),
                crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent
            )
            .await
        );
        let asked_at = async || {
            use crate::services::automation::list::LiveInputs;
            let inputs = registry.live_inputs(Some(channel)).await.unwrap();
            let [input] = inputs.as_slice() else {
                panic!("expected one running turn, got {inputs:?}");
            };
            input.human_message_at()
        };
        let before = asked_at().await;
        assert!(before.is_some());
        #[cfg(unix)]
        if provider == "antigravity" {
            let mut turn =
                adk_chat::services::chat::finish::execution_context::ExecutionContext::new(
                    shared.provider.clone(),
                    channel,
                    7,
                    snowflake,
                    "run it again".into(),
                );
            turn.receive(None, true);
            crate::server::routes::agents_input_result::tests::hold_recorded(
                channel,
                snowflake,
                &turn.input_origin_ids,
            );
            assert_eq!(asked_at().await, before);
        }
        assert_eq!(
            run_now("other").await.unwrap().status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            run_now("prompt-agent").await.unwrap().status(),
            StatusCode::OK
        );
        assert!(
            store
                .get_routine(id)
                .await
                .unwrap()
                .unwrap()
                .user_stopped_until
                .is_none()
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn prompt_rescheduled_during_a_run_is_delivered_at_the_new_time_pg() {
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    let dir = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let state = conditional_state(pool.clone(), dir.path());
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let due = "2000-01-01T00:00:00Z";
    let body = json!({"agent_id":"prompt-agent","prompt":"Review notes","schedule":"@every 10m","next_due_at":due});
    let (status, created) = prompt_request(&app, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let path = format!(
        "/api/routines/{}",
        created["routine"]["id"].as_str().unwrap()
    );
    let running = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    let patch = json!({"schedule":null,"next_due_at":due}).to_string();
    let (status, _, patched) =
        conditional_request(&app, "PATCH", &path, "100.64.0.1:1", &patch).await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    let loader = RoutineScriptLoader::new().unwrap();
    let mock = MockDiscord::start().await;
    let port = PromptInputProbe::new(mock.http.clone(), ("claude", PROMPT_CLAUDE, false));
    crate::services::routines::execute_claimed_script_run(
        &store,
        &loader,
        Some(&port),
        running,
        false,
        None,
    )
    .await
    .unwrap();
    assert_eq!(port.starts.lock().unwrap().len(), 1);
    for _ in 0..2 {
        run_due_tick(&store, &loader, Some(&port), None, 1, false)
            .await
            .unwrap();
        assert_eq!(port.starts.lock().unwrap().len(), 2);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn prompt_provider_channel_is_verified_and_thread_uses_that_parent_pg() {
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    let dir = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let state = conditional_state(pool.clone(), dir.path());
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let mut body = json!({"agent_id":"prompt-agent","prompt":"Review checklist","post_prompt":false,"schedule":"@every 10m","execution_mode":"thread","provider":"codex"});
    let (status, refused) = prompt_request(&app, &body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(
        refused["error"],
        "agent prompt-agent has no codex provider channel for this routine"
    );
    for (provider, model, error) in [
        ("dot", None, "unknown provider 'dot'"),
        (
            "auto",
            Some("sonnet"),
            "model 'sonnet' requires a fixed provider",
        ),
        (
            "claude",
            Some("no-such-model"),
            "unknown claude model 'no-such-model'",
        ),
    ] {
        let mut wrong = body.clone();
        wrong["provider"] = json!(provider);
        wrong["model"] = json!(model);
        let (status, refused) = prompt_request(&app, &wrong).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
        assert_eq!(refused["error"], error);
    }
    assert!(rows(&pool).await.is_empty());
    body["provider"] = json!("antigravity");
    let (status, created) = prompt_request(&app, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["routine"]["id"].as_str().unwrap();
    let persisted = rows(&pool).await;
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0]["provider"], "antigravity");
    assert!(persisted[0]["model"].is_null());
    let peer = "100.64.0.1:1";
    let (_, _, listed) = conditional_request(&app, "GET", "/api/automations", peer, "").await;
    let path = format!("/api/routines/{id}");
    let script = json!({"execution_mode":"script"}).to_string();
    let (patched, _, _) = conditional_request(&app, "PATCH", &path, peer, &script).await;
    assert_eq!(
        (&listed["items"][0]["channel_id"], patched),
        (
            &json!(PROMPT_AGY.to_string()),
            StatusCode::UNPROCESSABLE_ENTITY
        ),
        "{listed}"
    );
    for (change, shown) in [
        (json!({"provider":"auto"}), json!(["auto", null])),
        (
            json!({"provider":"antigravity"}),
            json!(["antigravity", null]),
        ),
    ] {
        let (status, _, edited) =
            conditional_request(&app, "PATCH", &path, peer, &change.to_string()).await;
        assert_eq!(status, StatusCode::OK, "{edited}");
        let routine = &edited["routine"];
        assert_eq!(json!([routine["provider"], routine["model"]]), shown);
    }
    let claimed = store.claim_run_now(id).await.unwrap().unwrap();
    let mock=MockDiscord::start_with(Arc::new(|method,path| {
        if *method == axum::http::Method::POST && path == format!("/api/v10/channels/{PROMPT_AGY}/threads") {
            Some((200,json!({"id":PROMPT_THREAD.to_string(),"type":11,"name":"알림","guild_id":"1234","parent_id":PROMPT_AGY.to_string()})))
        } else { Some((404,json!({"message":"unexpected fixture route"}))) }
    })).await;
    let port = PromptInputProbe::new(mock.http.clone(), ("antigravity", PROMPT_AGY, true));
    let loader = RoutineScriptLoader::new().unwrap();
    let outcome = crate::services::routines::execute_claimed_script_run(
        &store,
        &loader,
        Some(&port),
        claimed,
        false,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(outcome.status, "succeeded");
    assert_eq!(
        mock.calls_for(PROMPT_AGY),
        [format!("POST /api/v10/channels/{PROMPT_AGY}/threads")]
    );
    assert!(mock.calls_for(PROMPT_CLAUDE).is_empty());
    let request = &mock.requests_for(PROMPT_AGY)[0];
    let body: Value = serde_json::from_str(request.splitn(3, ' ').nth(2).unwrap()).unwrap();
    assert_eq!(body["name"], "알림");
    {
        let notices = port.payloads.lock().unwrap();
        let [RoutineNotice::Card(card)] = notices.as_slice() else {
            panic!("expected one reminder card");
        };
        assert_eq!(card.name, "알림");
        assert!(card.description.is_none() && card.detection.is_none());
    }
    assert_eq!(*port.notices.lock().unwrap(), [PROMPT_THREAD]);
    {
        let starts = port.starts.lock().unwrap();
        assert_eq!(starts.len(), 1);
        let input = &starts[0];
        assert_eq!(
            (
                input.provider.as_str(),
                input.parent_channel_id,
                input.channel_id
            ),
            ("antigravity", PROMPT_AGY, PROMPT_THREAD)
        );
        assert_eq!(input.prompt, "Review checklist");
        assert_eq!(
            input.origin_id,
            format!("routine:{id}:run:{}", outcome.run_id)
        );
    }
    pool.close().await;
    db.drop().await;
    let route = ("claude", PROMPT_CLAUDE, false);
    assert_eq!(
        thread_prompt_lands(route, 8484177, None, 403, None, None, true).await,
        None
    );
}

async fn thread_prompt_lands(
    route: (&'static str, u64, bool),
    thread: u64,
    chosen: Option<u64>,
    thread_answer: u16,
    answer_parent: Option<u64>,
    schedule: Option<&str>,
    auto_pause: bool,
) -> Option<[u64; 3]> {
    use crate::services::channel_roles::config_projection::remember_thread_parent;
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    let dir = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    sqlx::query("UPDATE agents SET discord_channel_cdx='8484063' WHERE id='prompt-agent'")
        .execute(&pool)
        .await
        .unwrap();
    remember_thread_parent(thread.into(), route.1.into());
    let state = conditional_state(pool.clone(), dir.path());
    let store = super::helpers::routine_store(&state).unwrap();
    let logger = super::helpers::routine_discord_logger(&state)
        .unwrap()
        .with_failure_threshold(3);
    let app = conditional_router(state);
    let mut body = json!({"agent_id":"prompt-agent","requester_channel_id":thread.to_string(),"source_message_url":format!("https://discord.com/channels/1234/{thread}/17"),"prompt":"Check the weather","next_due_at":chrono::Utc::now()-chrono::Duration::seconds(1)});
    if let Some(schedule) = schedule {
        body["schedule"] = json!(schedule);
    }
    let hidden = schedule.is_none() || thread_answer == 403;
    if hidden {
        body["post_prompt"] = json!(false);
    }
    if let Some(chosen) = chosen {
        body["delivery_channel_id"] = json!(chosen.to_string());
    }
    let (status, created) = prompt_request(&app, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let posted: Vec<(String, String)> =
        sqlx::query_as("SELECT target,content FROM message_outbox WHERE source='routine-runtime'")
            .fetch_all(&pool)
            .await
            .unwrap();
    let name = if hidden {
        "알림"
    } else {
        "Check the weather"
    };
    let made = format!("‘{name}’ 예약 작업을 만들었어요.");
    assert_eq!(posted, [(format!("channel:{thread}"), made)]);
    let mock = MockDiscord::start_with(Arc::new(move |_, path| {
        (path == format!("/api/v10/channels/{thread}")).then(|| (thread_answer, json!({
            "id":thread.to_string(), "type":if answer_parent.is_some() {11} else {0},
            "name":"Weather", "guild_id":"1234", "parent_id":answer_parent.map(|id| id.to_string()),
            "message":"Channel lookup failed", "code":10003
        })))
    }))
    .await;
    let port = PromptInputProbe::new(mock.http.clone(), route);
    let loader = RoutineScriptLoader::new().unwrap();
    let id = created["routine"]["id"].as_str().unwrap();
    let original = store.get_routine(id).await.unwrap().unwrap();
    let tick = async |port: Option<&PromptInputProbe>| {
        let (_, mut runs) = run_due_tick(
            &store,
            &loader,
            port.map(|port| port as _),
            Some(&logger),
            1,
            auto_pause,
        )
        .await
        .unwrap();
        runs.pop().unwrap()
    };
    let retried_once = thread_answer == 403 && schedule.is_none() && !auto_pause;
    if retried_once {
        assert_eq!(tick(None).await.status, "failed");
        elapse_start_retry(&pool, id).await;
    }
    let outcome = tick(Some(&port)).await;
    let after = store.get_routine(id).await.unwrap().unwrap();
    let result = if matches!(thread_answer, 200 | 404) {
        if thread_answer == 404 {
            assert_eq!(after.pause_reason.as_deref(), Some("completed"));
            assert!(after.next_due_at.is_none());
        }
        assert_eq!(outcome.status, "succeeded", "{:?}", outcome.error);
        let input = port.starts.lock().unwrap().pop().unwrap();
        let notice = port.notices.lock().unwrap().pop().unwrap();
        Some([input.parent_channel_id, input.channel_id, notice])
    } else {
        assert_eq!(outcome.status, "failed");
        if thread_answer == 503 {
            assert_eq!(after.status, "enabled");
            let wait = after.next_due_at.unwrap() - chrono::Utc::now();
            assert!((1..=30).contains(&wait.num_seconds()), "{wait}");
            for port in [Some(&port), None, Some(&port)] {
                elapse_start_retry(&pool, id).await;
                assert_eq!(tick(port).await.status, "failed");
            }
            let notices: Vec<(String, String)> = sqlx::query_as(
                "SELECT target,reason_code FROM message_outbox WHERE source='routine-runtime' AND reason_code <> 'routine_attached'"
            ).fetch_all(&pool).await.unwrap();
            assert_eq!(
                notices,
                [(
                    format!("channel:{thread}"),
                    String::from("routine_run_attention")
                )]
            );
        } else {
            let cards: Vec<String> = sqlx::query_scalar(
                "SELECT content FROM message_outbox WHERE reason_code='routine_run_attention'",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            let [card] = cards.as_slice() else {
                panic!("expected one failure card: {cards:?}");
            };
            assert!(
                card.starts_with("### 알림\n실행에 실패했어요.\n")
                    && !card.contains("Check the weather")
                    && (original.name == "알림" || !card.contains(original.name.as_str()))
            );
            assert_eq!(
                card.contains("이 채널에 다시 켜 달라고 쓰면 돼요."),
                auto_pause
            );
            let asks_time = auto_pause && schedule.is_none();
            assert_eq!(card.contains("시각과 함께 써 주세요."), asks_time);
            if auto_pause {
                assert_eq!(after.pause_reason.as_deref(), Some("failure"));
                assert!(after.next_due_at.is_none());
            } else if schedule.is_some() {
                assert_eq!(after.status, "enabled");
                assert!(
                    after
                        .next_due_at
                        .is_some_and(|due| due > chrono::Utc::now())
                );
            } else {
                assert!(after.next_due_at.is_none());
                assert_ne!(after.pause_reason.as_deref(), Some("completed"));
            }
        }
        assert!(after.in_flight_run_id.is_none());
        assert!(port.starts.lock().unwrap().is_empty() && port.notices.lock().unwrap().is_empty());
        None
    };
    pool.close().await;
    db.drop().await;
    result
}

#[tokio::test(flavor = "current_thread")]
async fn prompt_asked_in_a_thread_answers_there_until_the_thread_is_gone_pg() {
    for route in [
        ("claude", PROMPT_CLAUDE, false),
        ("codex", 8484063, false),
        ("antigravity", PROMPT_AGY, false),
    ] {
        let thread = route.1 + 1000;
        let landed = thread_prompt_lands(
            route,
            thread,
            None,
            200,
            Some(route.1),
            Some("@every 1d"),
            true,
        )
        .await;
        assert_eq!(landed, Some([route.1, thread, thread]));
    }
    let route = ("claude", PROMPT_CLAUDE, false);
    assert_eq!(
        thread_prompt_lands(route, 8484173, None, 404, None, None, true).await,
        Some([PROMPT_CLAUDE; 3])
    );
    let outage =
        thread_prompt_lands(route, 8484174, None, 503, None, Some("@every 1d"), true).await;
    assert_eq!(outage, None);
}

#[tokio::test(flavor = "current_thread")]
async fn prompt_follows_the_registered_channel_when_the_thread_has_another_parent_pg() {
    let route = ("claude", PROMPT_CLAUDE, false);
    for parent in [Some(8484063), None] {
        let landed =
            thread_prompt_lands(route, 8484175, None, 200, parent, Some("@every 1d"), true).await;
        assert_eq!(landed, Some([PROMPT_CLAUDE; 3]));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn thread_permission_denial_ends_the_attempt_without_parent_delivery_pg() {
    let route = ("claude", PROMPT_CLAUDE, false);
    let daily = Some("@every 1d");
    for (schedule, pause) in [(daily, false), (daily, true), (None, false)] {
        let landed = thread_prompt_lands(route, 8484176, None, 403, None, schedule, pause).await;
        assert_eq!(landed, None);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn prompt_asked_in_a_thread_goes_to_the_chosen_channel_pg() {
    let route = ("claude", PROMPT_CLAUDE, false);
    let landed = thread_prompt_lands(
        route,
        8484177,
        Some(PROMPT_CLAUDE),
        200,
        Some(route.1),
        Some("@every 1d"),
        true,
    )
    .await;
    assert_eq!(landed, Some([PROMPT_CLAUDE; 3]));
}

#[tokio::test(flavor = "current_thread")]
async fn run_now_audits_each_accepted_claim_and_its_verified_actor_pg() {
    let scripts = tempfile::tempdir().unwrap();
    std::fs::write(
        scripts.path().join("daily.js"),
        "agentdesk.routines.register({name:'daily',tick(){return {action:'complete'};}});",
    )
    .unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut state = conditional_state(pool.clone(), scripts.path());
    let store = super::helpers::routine_store(&state).unwrap();
    let (status, _, created) = conditional_request(
        &conditional_router(state.clone()),
        "POST",
        "/api/routines",
        "100.64.0.1:1",
        r#"{"script_ref":"daily.js","discord_thread_id":"864600000000000001"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["routine"]["id"].as_str().unwrap();
    let path = format!("/api/routines/{id}/run-now");
    let running = store.claim_run_now(id).await.unwrap().unwrap();
    let (status, refusal) = control(&state, "detach", id).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(refusal.to_string().contains("routine_running"), "{refusal}");
    let (status, _, _) = conditional_request(
        &conditional_router(state.clone()),
        "POST",
        &path,
        "100.64.0.1:1",
        "",
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    store
        .finish_run(&running.run_id, None, None, None, None)
        .await
        .unwrap();
    for (index, authenticated) in [false, true].into_iter().enumerate() {
        Arc::make_mut(&mut state.config).server.auth_token =
            authenticated.then(|| "fixture-bearer".into());
        let app = conditional_router(state.clone());
        let mut request = Request::post(&path).header("X-Agent-Id", "unverified-claim");
        if authenticated {
            request = request.header(header::AUTHORIZATION, "Bearer fixture-bearer");
        }
        let response = app
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let outcome: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 128 * 1024).await.unwrap())
                .unwrap();
        let run_id = &outcome["outcome"]["run_id"];
        let mut detail =
            json!({"routine_id":id, "run_id":run_id, "channel_id":"864600000000000001"});
        let actor = if authenticated {
            "api:server-admin"
        } else {
            detail["auth_strength"] = json!("none");
            "api:unverified:unverified-claim"
        };
        let rows: Vec<(String, String, String, Value)> = sqlx::query_as("SELECT entity_type, entity_id, actor, detail FROM audit_logs WHERE action='run_now' ORDER BY id").fetch_all(&pool).await.unwrap();
        assert_eq!(rows.len(), index + 1);
        assert_eq!(
            rows[index],
            (
                "channel".into(),
                "864600000000000001".into(),
                actor.into(),
                detail
            )
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_claim_omits_inactive_placement_and_follows_channel_policy_pg() {
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterDecision, IntakeRoutingMode, ObservedIntakeOutcome, pg_tests::ctx_for_channel,
        try_route_intake,
    };

    let scripts = tempfile::tempdir().unwrap();
    std::fs::write(
        scripts.path().join("daily.js"),
        "agentdesk.routines.register({name:'daily',tick(){return {action:'complete'};}});",
    )
    .unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(r#"
        INSERT INTO agents (id, name, provider, discord_channel_cc, preferred_intake_node_labels)
            VALUES ('routine-agent', 'Routine Agent', 'claude', '8484001', '["routine-worker"]');
        INSERT INTO worker_nodes (instance_id, labels, capabilities, last_heartbeat_at)
            VALUES ('worker-a', '["routine-worker"]', '{"intake_worker":{"enabled":true,"providers":["claude"]}}', NOW());
        "#)
        .execute(&pool).await.unwrap();
    let state = conditional_state(pool.clone(), scripts.path());
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let peer = "100.64.0.1:1";
    let (status, _, created) = conditional_request(
        &app, "POST", "/api/routines", peer,
        r#"{"agent_id":"routine-agent","script_ref":"daily.js","next_due_at":"2000-01-01T00:00:00Z"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = created["routine"]["id"].as_str().unwrap();
    let path = format!("/api/routines/{id}");
    let manual_path = format!("{path}/run-now");
    let claimed = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    assert_eq!(claimed.routine_id, id);
    let (status, _, renamed) =
        conditional_request(&app, "PATCH", &path, peer, r#"{"name":"renamed"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renamed["routine"]["name"], "renamed");
    let (status, _, _) = conditional_request(&app, "POST", &manual_path, peer, "").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        store
            .finish_run(&claimed.run_id, None, None, None, None)
            .await
            .unwrap()
    );
    let (status, _, manual) = conditional_request(&app, "POST", &manual_path, peer, "").await;
    assert_eq!(status, StatusCode::OK, "{manual}");
    assert_eq!(manual["outcome"]["status"], "succeeded");
    let (status, _, history) =
        conditional_request(&app, "GET", &format!("{path}/runs"), peer, "").await;
    assert_eq!(status, StatusCode::OK);
    let runs = history["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    for id in [
        claimed.run_id.as_str(),
        manual["outcome"]["run_id"].as_str().unwrap(),
    ] {
        let spec = &runs.iter().find(|run| run["id"] == id).unwrap()["run_spec"];
        assert_eq!(spec["agent_id"], "routine-agent");
        assert_eq!(spec["runner"]["script_ref"], "daily.js");
        assert!(spec.get("placement").is_none(), "{spec}");
    }
    assert!(created["routine"].get("execution_node").is_none());
    assert!(renamed["routine"].get("execution_node").is_none());
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Observe, "routine-child");
    ctx.policy_channel_id = "8484001";
    assert_eq!(
        try_route_intake(&pool, &ctx).await,
        IntakeRouterDecision::Observed {
            outcome: ObservedIntakeOutcome::WouldAssignNoOwnerToTarget {
                target_instance_id: "worker-a".into(),
            },
        }
    );
    pool.close().await;
    db.drop().await;
}

async fn conditional_request(
    app: &Router,
    method: &str,
    path: &str,
    peer: &str,
    body: &str,
) -> (StatusCode, HeaderMap, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Idempotency-Key", "delivery-A")
        .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = await_within(app.clone().oneshot(request), WAIT_CAP)
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, 128 * 1024).await.unwrap();
    (
        parts.status,
        parts.headers,
        serde_json::from_slice(&body).unwrap_or(Value::Null),
    )
}

fn wake_script(dir: &FsPath) {
    std::fs::write(
        dir.join("watch.js"),
        r#"agentdesk.routines.register({metadata: {check: {
            wake_on_check: true, entrypoint: "probe", prompt: "Inspect the result."
        }}});"#,
    )
    .unwrap();
}

#[tokio::test]
async fn wake_on_check_follows_the_script_at_registration_and_stays_fixed_on_patch_pg() {
    let root = tempfile::tempdir().unwrap();
    wake_script(root.path());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let mut state = conditional_state(pool.clone(), root.path());
    Arc::make_mut(&mut state.config).cluster.enabled = true;
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let mut body = json!({
        "script_ref": "watch.js", "schedule": "@every 5m", "agent_id": "prompt-agent",
        "next_due_at":"2000-01-01T00:00:00Z",
        "execution_mode": "channel", "name": "Watch", "wake_on_check": false
    });
    let mismatch = |status, response: &Value| {
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        let error = response["error"].as_str().unwrap();
        assert!(error.contains("request wake_on_check=false"), "{error}");
        assert!(
            error.contains("metadata.check.wake_on_check=true"),
            "{error}"
        );
        assert!(error.contains("omit wake_on_check"), "{error}");
    };
    let (status, refused) = prompt_request(&app, &body).await;
    mismatch(status, &refused);
    body.as_object_mut().unwrap().remove("wake_on_check");
    let (status, created) = prompt_request(&app, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["routine"]["wake_on_check"], true);
    assert_eq!(created["first_check"]["status"], "skipped");
    let path = format!(
        "/api/routines/{}",
        created["routine"]["id"].as_str().unwrap()
    );
    let peer = "100.64.0.1:1";
    let patch = r#"{"name":"Changed","wake_on_check":false}"#;
    let (status, _, refused) = conditional_request(&app, "PATCH", &path, peer, patch).await;
    mismatch(status, &refused);
    let (status, _, kept) =
        conditional_request(&app, "PATCH", &path, peer, r#"{"wake_on_check":true}"#).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["routine"]["wake_on_check"], true);
    assert_eq!(kept["first_check"]["status"], "skipped");
    let runs = format!("{path}/runs");

    let script = root.path().join("watch.js");
    std::fs::write(&script, "agentdesk.routines.register({tick() {}});").unwrap();
    let (status, _, refused) =
        conditional_request(&app, "PATCH", &path, peer, r#"{"name":"Changed"}"#).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    let error = refused["error"].as_str().unwrap();
    assert!(error.contains("stored wake_on_check=true"), "{error}");
    assert!(
        error.contains("metadata.check.wake_on_check=false"),
        "{error}"
    );
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(root.path(), &script).unwrap();
    run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    let (status, _, listed) = conditional_request(&app, "GET", "/api/routines", peer, "").await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let routines = listed["routines"].as_array().unwrap();
    assert_eq!(routines.len(), 1);
    assert_eq!(routines[0]["name"], "Watch");
    assert_eq!(routines[0]["wake_on_check"], true);
    let (_, _, history) = conditional_request(&app, "GET", &runs, peer, "").await;
    let reason = "wake check declaration mismatch";
    assert_eq!(routines[0]["last_run"]["result_json"]["reason"], reason);
    assert_eq!(history["runs"][0]["error"], reason);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn overdue_routine_names_the_global_stop_until_it_is_lifted_pg() {
    let scripts = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let app = conditional_router(conditional_state(pool.clone(), scripts.path()));
    let peer = "100.64.0.1:1";
    let path = "/api/routines";
    let body = r#"{"script_ref":"daily.js"}"#;
    let (status, _, created) = conditional_request(&app, "POST", path, peer, body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    sqlx::query("UPDATE routines SET next_due_at = NOW() - INTERVAL '2 minutes'")
        .execute(&pool)
        .await
        .unwrap();
    let reason = async || {
        let (status, _, listed) = conditional_request(&app, "GET", path, peer, "").await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        listed["routines"][0]["overdue_reason"].clone()
    };
    crate::db::global_stop::stop(&pool, None).await.unwrap();
    assert_eq!(
        reason().await,
        "모두 멈춤 상태예요. 다시 시작하면 실행돼요."
    );
    crate::db::global_stop::resume(&pool).await.unwrap();
    assert_eq!(reason().await, "컴퓨터가 예약을 시작하기를 기다려요.");
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn wake_check_timeout_rejects_registration_and_explains_a_failed_run_pg() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    wake_script(dir);
    let probe = |command: &str| {
        let path = dir.join("probe");
        std::fs::write(&path, format!("#!/bin/sh\n{command}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let mut state = conditional_state(pool.clone(), dir);
    Arc::make_mut(&mut state.config).cluster.enabled = false;
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let body = json!({
        "agent_id":"prompt-agent", "script_ref":"watch.js", "execution_mode":"thread",
        "schedule":"@every 5m", "name":"Watch", "check_input": {"key":"expected"}
    });
    probe("exec sleep 60");
    let (status, refused) = prompt_request(&app, &body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    let reason = "wake check timeout (15s)";
    assert!(refused["error"].as_str().unwrap().contains(reason));
    let peer = "100.64.0.1:1";
    let (_, _, listed) = conditional_request(&app, "GET", "/api/routines", peer, "").await;
    assert_eq!(listed["routines"], json!([]));

    probe("grep -q expected || kill -TERM $$; echo private; exit 1");
    let (status, created) = prompt_request(&app, &body).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["first_check"]["exitCode"], 1);
    assert!(!created.to_string().contains("private"));
    let path = format!(
        "/api/routines/{}",
        created["routine"]["id"].as_str().unwrap()
    );
    probe("grep -q expected");
    let (status, _, kept) =
        conditional_request(&app, "PATCH", &path, peer, r#"{"wake_on_check":true}"#).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["first_check"]["exitCode"], 0);
    let runs = format!("{path}/runs");
    let (_, _, history) = conditional_request(&app, "GET", &runs, peer, "").await;
    assert_eq!(history["runs"], json!([]));
    probe("kill -TERM $$");
    let edit = r#"{"name":"Invalid","execution_mode":"channel"}"#;
    let (status, _, refused) = conditional_request(&app, "PATCH", &path, peer, edit).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("without an exit code")
    );
    let edit = r#"{"name":"Now","next_due_at":"2000-01-01T00:00:00Z"}"#;
    let (status, _, due) = conditional_request(&app, "PATCH", &path, peer, edit).await;
    assert_eq!(status, StatusCode::OK, "{due}");
    assert_eq!(due["routine"]["execution_mode"], "thread");
    assert!(due["first_check"].is_null());
    probe("exec sleep 60");
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(dir, &dir.join("watch.js")).unwrap();
    use tracing_subscriber::prelude::*;
    #[derive(Clone, Default)]
    struct TickEvents(Arc<std::sync::Mutex<Vec<tracing::Level>>>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for TickEvents {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let meta = event.metadata();
            if meta.fields().field("routine_run_id").is_some()
                && meta.fields().field("routine_script").is_some()
            {
                self.0.lock().unwrap().push(*meta.level());
            }
        }
    }
    let events = TickEvents::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    let (_, _, listed) = conditional_request(&app, "GET", "/api/routines", peer, "").await;
    let (_, _, history) = conditional_request(&app, "GET", &runs, peer, "").await;
    assert_eq!(listed["routines"][0]["last_result"], reason);
    assert_eq!(
        listed["routines"][0]["last_run"]["result_json"]["reason"],
        reason
    );
    assert_eq!(history["runs"][0]["status"], "failed");
    assert_eq!(history["runs"][0]["error"], reason);
    assert_eq!(history["runs"][0]["result_json"]["reason"], reason);
    let levels = || std::mem::take(&mut *events.0.lock().unwrap());
    let timeout = levels();
    assert_eq!(
        timeout
            .iter()
            .filter(|&&l| l == tracing::Level::ERROR)
            .count(),
        0
    );
    assert!(timeout.contains(&tracing::Level::WARN));

    probe("kill -TERM $$");
    let edit = r#"{"next_due_at":"2000-01-02T00:00:00Z"}"#;
    let (status, _, due) = conditional_request(&app, "PATCH", &path, peer, edit).await;
    assert_eq!(status, StatusCode::OK, "{due}");
    let (_, failed) = run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(
        failed[0].error.as_deref(),
        Some("wake check terminated without an exit code")
    );
    assert_eq!(
        levels()
            .iter()
            .filter(|&&l| l == tracing::Level::ERROR)
            .count(),
        1
    );
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn conditional_routine_check_drives_actions_with_bounded_output_and_time_pg() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let app = conditional_router(conditional_state(pool.clone(), root.path()));
    let loader = RoutineScriptLoader::new().unwrap();
    let store = super::helpers::routine_store(&pg_route_state(pool.clone(), None)).unwrap();
    for (mode, command, action) in [
        ("change", "printf changed", "agent"),
        ("quiet", "printf quiet; exit 2", "skip"),
        (
            "large",
            "yes x | head -c 90000; yes e | head -c 90000 >&2",
            "complete",
        ),
        ("slow", "exec sleep 60", "complete"),
    ] {
        let entry = format!("{mode}.sh");
        let path = root.path().join(&entry);
        std::fs::write(&path, format!("#!/bin/sh\n{command}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let script = root.path().join(format!("{mode}.js"));
        std::fs::write(
            &script,
            format!(
                r#"
            agentdesk.routines.register({{
                name: "condition", metadata: {{check: {{entrypoint: "{entry}"}}}},
                tick(ctx) {{
                    const t = ctx.trigger;
                    if (!t || t.source !== "check") throw new Error("missing check");
                    if (t.stdout === "changed" && t.exitCode === 0)
                        return {{action: "agent", prompt: t.stdout}};
                    if (t.stdout === "quiet" && t.exitCode === 2)
                        return {{action: "skip", reason: t.stdout}};
                    return {{action: "complete", result: t}};
                }}
            }});
        "#
            ),
        )
        .unwrap();
        loader.load_script(root.path(), &script).unwrap();
        let (status, _, _) = conditional_request(
            &app,
            "POST",
            "/api/routines",
            "127.0.0.1:1",
            &json!({"script_ref":format!("{mode}.js"), "schedule":"@every 3600s", "next_due_at":"2000-01-01T00:00:00Z"})
                .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let start = std::time::Instant::now();

        let (_, runs) = await_within(
            run_due_tick(&store, &loader, None, None, 1, false),
            WAIT_CAP,
        )
        .await
        .unwrap();
        assert_eq!(runs[0].action, action, "{mode}: {:?}", runs[0]);
        if mode == "large" {
            let result = runs[0].result_json.as_ref().unwrap();
            assert_eq!(result["status"], "exited");
            assert_eq!(result["stdout"].as_str().unwrap().len(), 4096);
            assert_eq!(result["stderr"].as_str().unwrap().len(), 1024);
            assert_eq!(result["stdoutTruncated"], true);
        }
        if mode == "slow" {
            assert_eq!(runs[0].result_json.as_ref().unwrap()["status"], "timeout");
            assert!(start.elapsed() < WAIT_CAP);
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn conditional_routine_hook_replays_once_and_leaves_the_due_check_available_pg() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("event.js"), r#"
        agentdesk.routines.register({
            name: "event", metadata: {hook: true, check: {entrypoint: "missing.sh"}},
            tick(ctx) {
                if (ctx.trigger?.source === "hook" && ctx.trigger.deliveryId === "delivery-A"
                    && ctx.trigger.body.value === 42 && !ctx.checkpoint?.$adk)
                    return {action:"complete", result: "received", checkpoint:{$adk:"ignored", accepted:true}};
                if (ctx.trigger?.source === "check" && ctx.trigger.status === "error")
                    return {action:"complete", result:{checkRan:true}};
                throw new Error("unexpected trigger");
            }
        });
    "#).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let app = conditional_router(conditional_state(pool.clone(), root.path()));
    let (status, headers, attached) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        "100.64.0.1:1",
        &json!({"script_ref":"event.js", "hook":true, "schedule":"@every 3600s",
                "next_due_at":"2000-01-01T00:00:00Z", "checkpoint":{"$adk":"ignored"}})
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let hook = attached["hook"]["path"].as_str().expect("hook path");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let id = attached["routine"]["id"].as_str().unwrap();
    let due_at = &attached["routine"]["next_due_at"];
    let send = || conditional_request(&app, "POST", hook, "100.64.0.1:1", r#"{"value":42}"#);
    let ((status_a, _, a), (status_b, _, b)) = tokio::join!(send(), send());
    assert_eq!((status_a, status_b), (StatusCode::OK, StatusCode::OK));
    let (first, duplicate) = if a["run_id"].is_null() {
        (b, a)
    } else {
        (a, b)
    };
    assert_eq!(first["action"], "complete");
    let run_id = first["run_id"].as_str().unwrap();
    assert_eq!(
        duplicate,
        json!({"action":"skip", "reason":"duplicate_delivery", "run_id":null})
    );

    let routine_path = format!("/api/routines/{id}");
    let state = pg_route_state(pool.clone(), None);
    let store = super::helpers::routine_store(&state).unwrap();
    let routine = get_view(&state, id).await;
    assert_eq!(&routine["next_due_at"], due_at);
    assert_eq!(routine["checkpoint"], json!({"accepted":true}));
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_dir(root.path()).unwrap();
    let (_, runs) = run_due_tick(&store, &loader, None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(runs[0].result_json, Some(json!({"checkRan":true})));
    let (status, _, updated) = conditional_request(
        &app,
        "PATCH",
        &routine_path,
        "100.64.0.1:1",
        r#"{"name":"renamed-hook"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["routine"]["name"], "renamed-hook");
    assert_eq!(send().await.2, duplicate);
    let (_, _, history) = conditional_request(
        &app,
        "GET",
        &format!("{routine_path}/runs"),
        "100.64.0.1:1",
        "",
    )
    .await;
    let runs = history["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    let hook_run = runs.iter().find(|run| run["id"] == run_id).unwrap();
    assert_eq!(hook_run["run_spec"]["source"], "hook");
    assert!(hook_run["run_spec"].get("placement").is_none());
    let started = hook_run["discord_log_sections"]["started"]
        .as_str()
        .unwrap();
    assert!(
        started.lines().any(|line| line == "entry_path: hook"),
        "{started}"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn conditional_routine_hook_refuses_unauthorized_requests_with_uniform_not_found_pg() {
    let root = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let app = conditional_router(conditional_state(pool.clone(), root.path()));
    let (_, _, attached) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        "100.64.0.1:1",
        r#"{"script_ref":"event.js","hook":true}"#,
    )
    .await;
    let id = attached["routine"]["id"].as_str().unwrap();
    let hook = attached["hook"]["path"].as_str().expect("hook path");
    let (_, token) = hook.rsplit_once('/').unwrap();
    let missing = format!("/api/routines/missing/hook/{token}");
    for path in [format!("/api/routines/{id}/hook/wrong"), missing] {
        let (status, _, result) =
            conditional_request(&app, "POST", &path, "100.64.0.1:1", "{}").await;
        assert_eq!(
            (status, result),
            (StatusCode::NOT_FOUND, json!({"error":"not found"}))
        );
    }
    let (status, _, _) = conditional_request(&app, "POST", hook, "192.0.2.1:1", "{}").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) =
        conditional_request(&app, "POST", hook, "100.64.0.1:1", &"x".repeat(65537)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    let (_, _, plain) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        "100.64.0.1:1",
        r#"{"script_ref":"event.js","checkpoint":{"$adk":"ignored"}}"#,
    )
    .await;
    assert_eq!(plain["routine"]["checkpoint"], json!({}));
    let path = format!("/api/routines/{}", plain["routine"]["id"].as_str().unwrap());
    let (_, _, updated) = conditional_request(
        &app,
        "PATCH",
        &path,
        "100.64.0.1:1",
        r#"{"checkpoint":{"$adk":"ignored","count":1}}"#,
    )
    .await;
    assert_eq!(updated["routine"]["checkpoint"], json!({"count":1}));
    pool.close().await;
    db.drop().await;
}

async fn control(state: &AppState, name: &str, id: &str) -> (StatusCode, Value) {
    use super::{detach_routine, pause_routine, resume_routine};
    let (s, p) = (State(state.clone()), Path(id.to_string()));
    fn ok<T: serde::Serialize>(Json(body): Json<T>) -> (StatusCode, Json<Value>) {
        (StatusCode::OK, Json(json!(body)))
    }
    let result = match name {
        "pause" => pause_routine(s, axum::extract::Query(Default::default()), p)
            .await
            .map(ok),
        "resume" => resume_routine(
            s,
            axum::extract::Query(Default::default()),
            p,
            Json(Default::default()),
        )
        .await
        .map(ok),
        "resume_at" => {
            let due = json!({"next_due_at": "2999-01-01T00:00:00Z"});
            let body = Json(serde_json::from_value(due).unwrap());
            resume_routine(s, axum::extract::Query(Default::default()), p, body)
                .await
                .map(ok)
        }
        "detach" => detach_routine(s, axum::extract::Query(Default::default()), p)
            .await
            .map(ok),
        _ => unreachable!("{name}"),
    };
    let (status, Json(body)) = result.unwrap_or_else(|error| error.into_json_response());
    (status, body)
}

async fn get_view(state: &AppState, id: &str) -> Value {
    let store = super::helpers::routine_store(state).unwrap();
    let routine = store.get_routine(id).await.unwrap().expect("routine row");
    super::helpers::routines(state)
        .unwrap()
        .view(routine)
        .await
        .expect("routine view")
}

#[tokio::test]
async fn routine_list_keeps_dashboard_fields_and_omits_detached_history_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    sqlx::query(
        "INSERT INTO routines (id, script_ref, name, status, execution_mode, runner)
         SELECT 'daily-'||i, 'daily.js', 'daily', CASE WHEN i>77 THEN 'detached' ELSE 'paused' END, 'script', $1
         FROM generate_series(1,212) i",
    )
    .bind(json!({"kind":"quickjs","script_ref":"daily.js"}))
    .execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO routine_runs (id, routine_id, status, started_at, result_json)
         SELECT 'run-'||id, id, 'skipped', NOW(), jsonb_build_object(
            'reason','same_detection','input_thread_id','123','trace',repeat('x',5000))
         FROM routines WHERE status='paused'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        control(&state, "detach", "daily-77").await.0,
        StatusCode::OK
    );
    for (id, reason) in [
        ("daily-77", "routine_already_detached"),
        ("missing", "routine_missing"),
    ] {
        let (status, refusal) = control(&state, "detach", id).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(refusal.to_string().contains(reason), "{refusal}");
    }
    let app = conditional_router(state);
    let (status, _, list) =
        conditional_request(&app, "GET", "/api/routines", "100.64.0.1:1", "").await;
    assert_eq!(status, StatusCode::OK);
    let rows = list["routines"].as_array().unwrap();
    assert_eq!(rows.len(), 76);
    let size = serde_json::to_vec(&list).unwrap().len();
    assert!(size < 100_000, "{size}");
    for row in rows {
        let run = &row["last_run"];
        assert_eq!(run["status"], "skipped");
        assert!(run["started_at"].is_string());
        assert_eq!(
            run["result_json"],
            json!({"reason":"same_detection","input_thread_id":"123"})
        );
    }
    drop(app);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn retired_command_row_remains_readable_without_poisoning_quickjs_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    let directory = tempfile::tempdir().unwrap();
    let runner = json!({
        "kind": "command", "program": std::env::current_exe().unwrap(), "args": [], "cwd": directory.path()
    });
    sqlx::query(
        "INSERT INTO routines (id, script_ref, name, status, execution_mode, runner)
         VALUES ('old-command', NULL, 'old', 'enabled', 'script', $1),
                ('valid-quickjs', 'daily.js', 'daily', 'paused', 'script', $2)",
    )
    .bind(&runner)
    .bind(json!({"kind": "quickjs", "script_ref": "daily.js"}))
    .execute(&pool)
    .await
    .unwrap();

    let view = get_view(&state, "old-command").await;
    assert_eq!(view.get("script_ref"), Some(&Value::Null));
    assert_eq!(view["execution_mode"], "script");
    assert_eq!(view.get("effective_execution_mode"), Some(&Value::Null));
    assert_eq!(view["execution_compatibility"], "retired");
    assert_eq!(view["runner"], runner);

    let app = conditional_router(state.clone());
    let peer = "100.64.0.1:1";
    let (status, _, list) = conditional_request(&app, "GET", "/api/routines", peer, "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(list.get("default_timeout_secs").is_none());
    let items = list["routines"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let old = items
        .iter()
        .find(|item| item["id"] == "old-command")
        .unwrap();
    let mut expected = view;
    expected["last_run"] = Value::Null;
    assert_eq!(old, &expected);
    let live = items
        .iter()
        .find(|item| item["id"] == "valid-quickjs")
        .unwrap();
    assert_eq!(live["effective_execution_mode"], "script");
    assert_eq!(
        live["runner"],
        json!({"kind": "quickjs", "script_ref": "daily.js"})
    );

    let (status, _, resumed) = conditional_request(
        &app,
        "POST",
        "/api/routines/valid-quickjs/resume",
        peer,
        r#"{"next_due_at":"2030-01-01T00:00:00Z"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resumed["ok"], true);
    assert_eq!(resumed["routine_id"], "valid-quickjs");
    assert!(resumed.get("discord_log").is_some());
    assert_eq!(get_view(&state, "valid-quickjs").await["status"], "enabled");

    let refusal = patch_routine(
        State(state.clone()),
        Path("old-command".to_string()),
        Json(
            serde_json::from_value(
                json!({"execution_mode": "script", "runner": runner, "name": "replaced"}),
            )
            .unwrap(),
        ),
    )
    .await
    .expect_err("an explicit command cannot be registered again");
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(get_view(&state, "old-command").await["name"], "old");

    for (id, mode, runner) in [
        ("no-runner", None, None),
        (
            "quickjs-runner",
            Some("thread"),
            Some(r#"{"kind": "quickjs"}"#),
        ),
    ] {
        let error = sqlx::query(
            "INSERT INTO routines (id, script_ref, name, execution_strategy, execution_mode, runner)
             VALUES ($1, NULL, 'x', 'fresh', $2, $3::jsonb)",
        )
        .bind(id)
        .bind(mode)
        .bind(runner)
        .execute(&pool)
        .await
        .expect_err("only a command runner may omit script_ref");
        assert!(
            error
                .to_string()
                .contains("routines_script_ref_runner_check"),
            "{id}: {error}"
        );
    }

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn command_registration_is_refused_without_storing_the_runner_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    let executable = std::env::current_exe().unwrap();
    let directory = tempfile::tempdir().unwrap();
    for runner in [
        json!({"kind": "command", "program": executable, "args": [], "cwd": directory.path()}),
        json!({"kind": "command"}),
    ] {
        let body = json!({"name": "report", "execution_mode": "script", "runner": runner});
        let refused = attach_routine(
            State(state.clone()),
            Json(serde_json::from_value(body).unwrap()),
        )
        .await
        .expect_err("no command runner may be registered");
        assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM routines")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0, "refused requests must not write");

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_schedule_notifies_and_deadline_ignores_claimed_rows_pg() {
    use crate::server::routine_runtime::execution_deadline;
    use crate::services::chat::pg_wakeup::{Topic, subscribe};
    use chrono::Utc;
    use std::time::Duration as Wait;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc)
         VALUES ('boot-agent', 'boot agent', 'claude', '6551001')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
        std::sync::Arc::new(pool.clone()),
        "Asia/Seoul",
        256 * 1024,
    );
    let mut wakeup = subscribe(store.pool(), Topic::RoutineDue);
    tokio::time::timeout(Wait::from_secs(5), wakeup.changed())
        .await
        .unwrap();
    assert!(execution_deadline(store.pool()).await.unwrap().1.is_none());

    let due = Utc::now() + chrono::Duration::minutes(10);
    let scheduled = NewRoutine {
        description: None,
        is_test: false,
        agent_id: Some("boot-agent".into()),
        fallback_agent_id: None,
        max_retries: Some(0),
        script_ref: Some("notify.js".into()),
        name: "notify".into(),
        status: None,
        execution_strategy: "persistent".into(),
        post_prompt: None,
        source_message_url: None,
        schedule: None,
        next_due_at: Some(due),
        checkpoint: None,
        discord_thread_id: Some("111".into()),
        timeout_secs: None,
    };
    let row = store.attach_routine(scheduled).await.unwrap();
    tokio::time::timeout(Wait::from_secs(1), wakeup.changed())
        .await
        .unwrap();
    let observed = execution_deadline(store.pool()).await.unwrap().1.unwrap();
    assert_eq!(observed.timestamp_millis(), due.timestamp_millis());
    assert!(store.claim_due_runs(1).await.unwrap().is_empty());

    sqlx::query("UPDATE routines SET next_due_at = NOW() WHERE id = $1")
        .bind(&row.id)
        .execute(&pool)
        .await
        .unwrap();
    tokio::time::timeout(Wait::from_secs(1), wakeup.changed())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO routines (id, status, name, script_ref, next_due_at)
         SELECT 'foreign-' || n, 'enabled', 'foreign', 'foreign.js', NOW() - interval '10 minutes'
         FROM generate_series(1, 65) AS n",
    )
    .execute(&pool)
    .await
    .unwrap();
    let placement_store = &store;
    let held = store
        .claim_placed_due_runs(1, |(_, agent, ..)| async move {
            if agent.is_none() {
                return Ok(false);
            }
            crate::db::global_stop::stop(placement_store.pool(), None).await?;
            Ok(true)
        })
        .await
        .unwrap();
    assert!(
        held.is_empty(),
        "global stop during placement must prevent the claim"
    );
    crate::db::global_stop::resume(&pool).await.unwrap();
    let claimed = store
        .claim_placed_due_runs(1, |(id, agent, ..)| async move {
            Ok(agent.is_some()
                && placement_store
                    .get_routine(&id)
                    .await?
                    .is_some_and(|r| r.agent_id.as_deref() == Some("boot-agent")))
        })
        .await
        .unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].routine_id, row.id);
    sqlx::query("UPDATE routines SET status = 'paused' WHERE id LIKE 'foreign-%'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(execution_deadline(store.pool()).await.unwrap().1.is_none());
    drop(wakeup);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
mod placement {
    use super::*;
    use crate::server::routine_runtime::is_local_routine;
    use crate::services::chat::status::register_inject_runtime;
    use crate::services::cluster::intake_router_hook::owner_record::snapshot::tests::Fixture;
    use crate::services::cluster::node_registry::ClusterRuntime;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override};

    #[tokio::test]
    async fn routine_unavailable_node_records_disposition() {
        let _live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let f = Fixture::new("8484031").await;
        let scripts = tempfile::tempdir().unwrap();
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let bot = register_inject_runtime(&registry, &[8484031], None).await;
        let mut state = conditional_state(f.pool.clone(), scripts.path());
        state.health_registry = Some(registry.clone());
        state.cluster_instance_id = Some("mac-b".into());
        let config = Arc::make_mut(&mut state.config);
        config.cluster.enabled = true;
        config.cluster.instance_id = state.cluster_instance_id.clone();
        config.cluster.gateway_preferred_instance_id = state.cluster_instance_id.clone();
        config.agents = serde_json::from_value(json!([{"id":"custody-agent","name":"fixture",
            "channels":{"claude":{"id":f.channel,"runtime":"tui","o_home":"mac-a"}}}]))
        .unwrap();
        config.tui_o = serde_json::from_value(json!({"writer":{"all_tui":true}})).unwrap();
        let _boot = test_override::force_boot(BootChannels::validate(config).unwrap());
        crate::config_live_reload::install(config.clone());
        sqlx::query("UPDATE worker_nodes SET process_id=$1, last_heartbeat_at=NOW(), effective_role=CASE WHEN instance_id='mac-b' THEN 'hub' ELSE 'worker' END")
            .bind(i64::from(std::process::id())).execute(&f.pool).await.unwrap();
        sqlx::query(
            "UPDATE agents SET discord_channel_cc=discord_channel_id WHERE id='custody-agent'",
        )
        .execute(&f.pool)
        .await
        .unwrap();
        let gateway =
            adk_discord::connect::routine_gateway_for_test(&f.pool, &bot.token_hash).await;
        let store = super::super::helpers::routine_store(&state).unwrap();
        let app = conditional_router(state.clone());
        let peer = "100.64.0.1:1";
        let (status, _, created) = conditional_request(&app, "POST", "/api/routines", peer,
            r#"{"agent_id":"custody-agent","execution_mode":"channel","script_ref":"run.js","hook":true,"next_due_at":"2000-01-01T00:00:00Z"}"#).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["routine"]["id"].as_str().unwrap();
        let hook = created["hook"]["path"].as_str().unwrap();
        let manual = format!("/api/routines/{id}/run-now");
        let file = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file.reopen().unwrap()))
            .finish();
        let _logs = tracing::subscriber::set_default(subscriber);
        let events = || {
            std::fs::read_to_string(file.path())
                .unwrap()
                .lines()
                .filter(|line| line.contains("routine placement disposition"))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let cluster = ClusterRuntime::test_node("mac-b", true);
        let local = |candidate| is_local_routine(&store, &cluster, Some(&registry), candidate);
        let claim = || store.claim_placed_due_runs(1, local);
        let worker = ClusterRuntime::test_node("mac-a", false);
        let on_worker = |candidate| is_local_routine(&store, &worker, Some(&registry), candidate);
        let agent = Some("custody-agent".into());
        assert!(
            on_worker((id.into(), agent, Some("channel".into()), None))
                .await
                .unwrap()
        );
        let script = (id.into(), None, Some("script".into()), None);
        assert!(!on_worker(script).await.unwrap());
        assert!(claim().await.unwrap().is_empty());
        assert!(events().is_empty());
        sqlx::query("UPDATE worker_nodes SET last_heartbeat_at=NOW()-INTERVAL '10 minutes' WHERE instance_id='mac-a'")
            .execute(&f.pool).await.unwrap();
        assert!(claim().await.unwrap().is_empty());
        for path in [manual.as_str(), hook] {
            let (status, _, body) =
                conditional_request(&app, "POST", path, peer, r#"{"body":"private-probe"}"#).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body["error"], "routine execution node unavailable");
        }
        state.cluster_instance_id = None;
        let unconfigured = conditional_router(state);
        let rejected = conditional_request(&unconfigured, "POST", &manual, peer, "").await;
        assert_eq!(rejected.0, StatusCode::CONFLICT);
        let row = store.get_routine(id).await.unwrap().unwrap();
        assert_eq!(
            row.next_due_at,
            Some("2000-01-01T00:00:00Z".parse().unwrap())
        );
        assert!(row.in_flight_run_id.is_none() && store.list_runs(id, 1).await.unwrap().is_empty());
        let actual = events();
        assert_eq!(actual.len(), 4, "{actual:?}");
        for (line, (entry, reason, outcome)) in actual.iter().zip([
            ("scheduled", "execution_target_unavailable", "waiting"),
            ("manual", "execution_target_unavailable", "rejected"),
            ("hook", "execution_target_unavailable", "rejected"),
            ("manual", "local_instance_unconfigured", "rejected"),
        ]) {
            let fields = [
                ("routine_id", id),
                ("entry_path", entry),
                ("reason", reason),
                ("disposition", outcome),
            ];
            for (key, value) in fields {
                let field = format!("{key}={value}");
                assert!(line.split_whitespace().any(|word| word == field), "{line}");
            }
            assert!(
                !line.contains("private-probe") && !line.contains(hook.rsplit('/').next().unwrap())
            );
        }
        gateway.unlock().await.unwrap();
        f.finish().await;
    }

    #[tokio::test]
    async fn scheduled_slot_waits_for_its_reconciled_owner_before_claim_pg() {
        use std::sync::atomic::Ordering;

        let _live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let f = Fixture::new("8484051").await;
        let config = serde_json::from_value(json!({
            "server": {},
            "cluster": {"enabled": true, "instance_id": "mac-b", "gateway_preferred_instance_id": "mac-b"}
        })).unwrap();
        crate::config_live_reload::install(config);
        sqlx::query("UPDATE worker_nodes SET process_id=$1, last_heartbeat_at=NOW(), effective_role=CASE WHEN instance_id='mac-b' THEN 'hub' ELSE 'worker' END")
            .bind(i64::from(std::process::id())).execute(&f.pool).await.unwrap();
        sqlx::raw_sql("UPDATE agents SET discord_channel_cc=discord_channel_id, provider_channels=jsonb_build_object('antigravity','8484053'), default_execution_node_id=NULL WHERE id='custody-agent';
             INSERT INTO agents (id, name, provider, discord_channel_cc) VALUES ('ready-agent', 'ready', 'claude', '8484052')")
            .execute(&f.pool).await.unwrap();
        let registry = crate::services::chat::outbound::registry::new_registry();
        register_inject_runtime(&registry, &[8484052], None).await;
        let owner = register_inject_runtime(&registry, &[8484051], None).await;
        let alternate = crate::services::chat::status::register_inject_runtime_for_provider(
            &registry,
            &[8484053],
            None,
            crate::domain::provider::ProviderKind::Antigravity,
        )
        .await;
        let gateway =
            adk_discord::connect::routine_gateway_for_test(&f.pool, &owner.token_hash).await;
        let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
            Arc::new(f.pool.clone()),
            "Asia/Seoul",
            1024,
        );
        let standalone =
            crate::services::cluster::node_registry::bootstrap(&Default::default(), None).await;
        for (id, node, owner, provider) in [
            ("channel", standalone, &alternate, Some("antigravity")),
            (
                "thread",
                ClusterRuntime::test_node("mac-b", true),
                &owner,
                None,
            ),
        ] {
            let insert = async |routine: &str, agent: &str, provider: Option<&str>| {
                sqlx::query("INSERT INTO routines (id, agent_id, name, script_ref, execution_mode, provider, status, next_due_at) VALUES ($1, $2, $1, 'run.js', $3, $4, 'enabled', '2000-01-01')")
                    .bind(routine).bind(agent).bind(id).bind(provider)
                    .execute(&f.pool).await.unwrap();
            };
            insert(id, "custody-agent", provider).await;
            let due = store.get_routine(id).await.unwrap().unwrap();
            let claim = || {
                store.claim_placed_due_runs(1, |candidate| {
                    is_local_routine(&store, &node, Some(&registry), candidate)
                })
            };
            for (done, restarting) in [(false, false), (true, true)] {
                owner.restart.reconcile_done.store(done, Ordering::Release);
                owner
                    .restart
                    .restart_pending
                    .store(restarting, Ordering::Release);
                assert!(
                    claim().await.unwrap().is_empty(),
                    "{id}: {done}/{restarting}"
                );
                assert_eq!(store.get_routine(id).await.unwrap().unwrap(), due);
                assert!(store.list_runs(id, 2).await.unwrap().is_empty());
                if !done {
                    let peer = format!("{id}-peer");
                    insert(&peer, "ready-agent", None).await;
                    let claimed = claim().await.unwrap();
                    assert_eq!(claimed.len(), 1);
                    assert_eq!(claimed[0].routine_id, peer);
                }
            }
            owner
                .restart
                .restart_pending
                .store(false, Ordering::Release);
            let claimed = claim().await.unwrap();
            assert_eq!(claimed.len(), 1);
            assert_eq!(claimed[0].routine_id, id);
            assert!(claim().await.unwrap().is_empty());
            let runs = store.list_runs(id, 2).await.unwrap();
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].id, claimed[0].run_id);
            assert_eq!(runs[0].status, "running");
        }
        gateway.unlock().await.unwrap();
        f.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn automations_isolate_requesters_and_stop_leaves_nothing_live_pg() {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
    use crate::services::provider::CancelToken;
    use crate::services::turn_orchestrator::{
        Intervention, InterventionMode, QueuePersistenceContext,
    };

    let root = crate::config::runtime_root().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc) VALUES
         ('agent-a', 'a', 'claude', '8540001'), ('agent-b', 'b', 'claude', '8540002')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let shared = make_shared_data_for_tests();
    let registry = crate::services::chat::outbound::registry::new_registry();
    registry.register("claude".into(), shared.clone()).await;
    let mut state = conditional_state(pool.clone(), &root);
    state.health_registry = Some(Arc::new(registry));
    let app = conditional_router(state.clone());
    let call = async |method: &str, path: &str, body: Value| {
        let body = body.to_string();
        let (status, _, answer) =
            conditional_request(&app, method, path, "127.0.0.1:1", &body).await;
        (status, answer)
    };
    let (status, all) = call("GET", "/api/automations", Value::Null).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the unified list must answer: {all}"
    );

    let (mailboxes, queue_token) = shared.queue_fixture_parts();
    let (user_a, user_b) = (854_000_000_000_000_001, 854_000_000_000_000_002);
    let bot = 854_000_000_000_000_003;
    shared.settings.write().await.allowed_bot_ids.push(bot);
    let mut turns = Vec::new();
    for (channel, user, message) in [
        (8_540_001, user_a, 11),
        (8_540_002, user_b, 21),
        (8_540_003, bot, 41),
    ] {
        let mailbox = mailboxes.handle(ChannelId::new(channel));
        let token = Arc::new(CancelToken::new());
        let (owner, message) = (UserId::new(user), MessageId::new(message));
        assert!(mailbox.try_start_turn(token, owner, message).await);
        turns.push(mailbox);
    }
    let waiting = |author, id| Intervention {
        author_id: UserId::new(author),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: crate::services::chat::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "private-input-8540".into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    };
    let queued = [waiting(user_a, 31), waiting(user_b, 32)];
    let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, queue_token, None);
    for item in queued {
        crate::services::turn_orchestrator::test_support::admit_v2_fixture(
            &turns[1],
            ChannelId::new(8_540_002),
            item,
            &persistence,
        )
        .await
        .unwrap();
    }

    let register = async |fields: Value| {
        let mut body = json!({"script_ref": "daily.js", "schedule": "@every 5m"});
        for (key, value) in fields.as_object().unwrap() {
            body[key] = value.clone();
        }
        let (status, created) = call("POST", "/api/routines", body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let token = created["hook"]["path"].as_str().map(str::to_string);
        (
            created["routine"]["id"].as_str().unwrap().to_string(),
            token,
        )
    };
    let watch = |agent: &str, channel: &str| {
        json!({
            "script_ref": "builtin/watch-web", "execution_mode": "channel", "agent_id": agent,
            "wake_on_check": true, "requester_channel_id": channel,
            "check_input": {
                "url": "https://example.com/private-path-8540", "expect": {"status": 200}
            },
        })
    };
    let (watch_a, _) = crate::services::routines::builtin_check::WATCH_PAGE_FOR_TEST
        .scope("", register(watch("agent-a", "8540001")))
        .await;
    let (schedule_a, _) = register(json!({
        "agent_id": "agent-a", "one_shot": true, "execution_mode": "channel",
        "requester_channel_id": "8540001",
    }))
    .await;
    let (routine_a, hook) = register(json!({
        "agent_id": "agent-a", "hook": true, "requester_channel_id": "8540001",
        "check_input": {"repo": "private-js-8540"},
    }))
    .await;
    let (watch_b, _) = crate::services::routines::builtin_check::WATCH_PAGE_FOR_TEST
        .scope("", register(watch("agent-b", "8540002")))
        .await;
    let mut unreachable = watch("agent-b", "8540002");
    unreachable["schedule"] = json!("@every 5m");
    unreachable["check_input"]["url"] = json!("https://watch.invalid/");
    let (status, down) = call("POST", "/api/routines", unreachable).await;
    assert_eq!(status, StatusCode::CREATED, "{down}");
    assert_eq!(down["routine"]["last_result"], "지금은 접속되지 않아요.");
    let down = down["routine"]["id"].as_str().unwrap();
    let (_, listed) = call("GET", "/api/automations", Value::Null).await;
    for item in listed["items"].as_array().unwrap() {
        let notice = (item["id"] == format!("routine:{down}")).then_some("지금은 접속되지 않아요.");
        assert_eq!(item["notice"], json!(notice), "{item}");
    }
    let (_, listed) = call("GET", "/api/routines?agent_id=agent-b", Value::Null).await;
    assert!(listed.to_string().contains("지금은 접속되지 않아요."));
    sqlx::query("UPDATE routines SET runner=jsonb_set(runner,'{$adk,requested_in_thread}','true') WHERE id=$1")
        .bind(down)
        .execute(&pool)
        .await
        .unwrap();
    let logged = crate::services::routines::RoutineDiscordLogger::new(Arc::new(pool.clone()), None)
        .log_routine_event_by_id(
            &super::helpers::routine_store(&state).unwrap(),
            down,
            crate::services::routines::RoutineLifecycleEvent::Attached,
        )
        .await;
    assert_eq!(logged.status, "ok", "{:?}", logged.warning);
    let told: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM message_outbox WHERE content LIKE '%만들었어요. 지금은 접속되지 않아요.')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(told);
    let (status, body) = call("POST", &format!("/api/routines/{down}/detach"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (unknown, _) = register(json!({"agent_id": "agent-a"})).await;
    let refused = json!({
        "script_ref": "daily.js", "agent_id": "agent-a", "requester_channel_id": "8540002",
    });
    let (status, body) = call("POST", "/api/routines", refused).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let ids = |list: &Value| -> std::collections::BTreeSet<String> {
        let items = list["items"].as_array().unwrap().iter();
        let live = items.filter(|item| item["allowed_actions"] == json!(["stop"]));
        live.map(|item| item["id"].as_str().unwrap().to_string())
            .collect()
    };
    let set = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect();
    let routine = |id: &str| format!("routine:{id}");
    let own = "/api/automations?requester=me&caller_channel_id=8540001";
    let (status, listed) = call("GET", own, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["complete"], true, "{listed}");
    let (a, b, c) = (routine(&watch_a), routine(&schedule_a), routine(&routine_a));
    let turn_a = "turn:8540001:11";
    let owned = [a.as_str(), &b, &c, turn_a, "input:8540002:31"];
    assert_eq!(ids(&listed), set(&owned), "{listed}");
    let secret = hook.unwrap().rsplit('/').next().unwrap().to_string();
    for private in ["check_input", "private-", "tokenSha256", &secret] {
        assert!(!listed.to_string().contains(private), "{private}: {listed}");
    }
    let (status, body) = call(
        "GET",
        "/api/automations?caller_channel_id=8540009",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let stop = async |fields: Value| {
        let mut body = json!({"action": "stop", "caller_channel_id": "8540001"});
        for (key, value) in fields.as_object().unwrap() {
            body[key] = value.clone();
        }
        call("POST", "/api/automations/control", body).await
    };
    let bot_list = "/api/automations?requester=me&caller_channel_id=8540003";
    for (status, body) in [
        call("GET", bot_list, Value::Null).await,
        stop(json!({"scope":"item", "id":a, "caller_channel_id":"8540003"})).await,
    ] {
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "policy");
        assert_eq!(body["context"]["reason"], "automation_requester_unverified");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("Discord 글로 연 턴"));
        assert!(error.contains("agentdesk guide automation"));
        assert!(body.get("items").is_none());
    }
    for other in [
        routine(&watch_b),
        routine(&unknown),
        "turn:8540002:21".into(),
    ] {
        let (status, body) = stop(json!({"scope": "item", "id": other})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{other}: {body}");
    }
    let foreign = json!({"scope": "requester", "requester_user_id": user_b.to_string()});
    let (status, body) = stop(foreign).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let store = super::helpers::routine_store(&state).unwrap();
    let running = store.claim_run_now(&schedule_a).await.unwrap().unwrap();
    let others = async || {
        let rows = rows(&pool).await.into_iter();
        rows.filter(|row| [&watch_b, &unknown].contains(&&row["id"].as_str().unwrap().to_string()))
            .collect::<Vec<_>>()
    };
    let before = others().await;
    let (status, stopped) = stop(json!({"scope": "requester"})).await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    let outcome = |id: &str| {
        let results = stopped["results"].as_array().unwrap();
        let found = results.iter().find(|result| result["id"] == id);
        found.map(|result| result["result"].clone())
    };
    for id in [&a, &b, &c] {
        assert_eq!(outcome(id), Some(json!("stopped")), "{stopped}");
    }
    assert_eq!(outcome(turn_a), Some(json!("caller_turn")), "{stopped}");
    let input = outcome("input:8540002:31");
    assert_eq!(input, Some(json!("cancelled_before_start")), "{stopped}");
    assert_eq!(stopped["results"].as_array().unwrap().len(), 5, "{stopped}");

    let (_, listed) = call("GET", own, Value::Null).await;
    assert_eq!(ids(&listed), set(&[turn_a]), "{listed}");
    assert_eq!(others().await, before);
    let (_, all) = call("GET", "/api/automations", Value::Null).await;
    let (b_watch, no_requester) = (routine(&watch_b), routine(&unknown));
    let left = [
        b_watch.as_str(),
        &no_requester,
        turn_a,
        "turn:8540002:21",
        "turn:8540003:41",
        "input:8540002:32",
    ];
    assert_eq!(ids(&all), set(&left), "{all}");
    let run: (String, bool) =
        sqlx::query_as("SELECT status, lease_expires_at IS NULL FROM routine_runs WHERE id = $1")
            .bind(&running.run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(run, ("skipped".to_string(), true));

    sqlx::query("UPDATE routines SET next_due_at = NOW() - INTERVAL '1 minute'")
        .execute(&pool)
        .await
        .unwrap();
    let claimed = store.claim_due_runs(10).await.unwrap().into_iter();
    let claimed: std::collections::BTreeSet<_> = claimed.map(|run| run.routine_id).collect();
    assert_eq!(claimed, set(&[watch_b.as_str(), &unknown]));

    shared.settings.write().await.owner_user_id = Some(user_a);
    let control = "/api/automations/control";
    let from_turn = async |action: &str, expected: &Value| {
        let body = json!({"scope":"all", "action":action, "caller_channel_id":"8540001"});
        let (status, answer) = call("POST", control, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        assert_eq!(answer["error"], "global_stop_local_operator_only");
        let (_, listed) = call("GET", "/api/automations", Value::Null).await;
        assert_eq!(&listed["global_stop"], expected);
    };
    from_turn("stop", &Value::Null).await;
    let (status, stopped) = call("POST", control, json!({"scope":"all", "action":"stop"})).await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert!(stopped["global_stop"].is_object());
    from_turn("resume", &stopped["global_stop"]).await;
    for extra in [
        json!({"id":"turn:8540001:11"}),
        json!({"requester_user_id":user_a.to_string()}),
    ] {
        let mut body = extra;
        body["action"] = json!("stop");
        body["scope"] = json!("all");
        body["caller_channel_id"] = json!("8540001");
        let (status, answer) = call("POST", control, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    }
    pool.close().await;
    db.drop().await;
}

struct StopFixture {
    state: AppState,
    pool: sqlx::PgPool,
    db: TestPostgresDb,
}

impl StopFixture {
    async fn new() -> Self {
        let root = crate::config::runtime_root().unwrap();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_cc) VALUES
             ('agent-a', 'a', 'claude', '8540001'), ('agent-b', 'b', 'claude', '8540002')",
        )
        .execute(&pool)
        .await
        .unwrap();
        Self {
            state: conditional_state(pool.clone(), &root),
            pool,
            db,
        }
    }

    async fn stop(&self, inputs: &Arc<OneInput>, id: &str) -> Option<Value> {
        use crate::services::automation::{list, stop};
        let mut service = list::Automations::new(&self.state).unwrap();
        service.registry = Some(inputs.clone());
        let scope = stop::Scope::Item(id.into());
        let stopped = service.stop(scope, &list::Viewer::Operator, None, inputs.as_ref());
        let results = Box::pin(stopped).await.unwrap()?;
        let own = results.into_iter().find(|result| result.id == id);
        Some(serde_json::to_value(own).unwrap())
    }

    async fn finish(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

struct StopNode {
    shared: Arc<crate::services::chat::SharedData>,
    app: Router,
    turn: Arc<crate::services::provider::CancelToken>,
    interrupts: Arc<std::sync::Mutex<Vec<String>>>,
}

impl StopNode {
    async fn boot(f: &StopFixture, api_opens_late: bool) -> Self {
        use crate::domain::ids::{ChannelId, MessageId, UserId};
        use crate::domain::provider::ProviderKind;
        use crate::services::chat::local_api::with_scoped_for_tests;
        use crate::services::turn_orchestrator::QueuePersistenceContext;
        use crate::services::turn_orchestrator::queued_head::root_test_support::human;
        use adk_chat::services::chat::global_stop::follow;
        use axum::middleware::{Next, from_fn};
        use std::sync::atomic::Ordering::SeqCst;

        let pool = Some(f.pool.clone());
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(pool);
        if api_opens_late {
            Arc::get_mut(&mut shared).unwrap().token_hash = "global-stop-second-node".into();
        }
        shared.restart.reconcile_done.store(true, SeqCst);
        let registry = crate::services::chat::outbound::registry::new_registry();
        registry.register("claude".into(), shared.clone()).await;
        let mut state = f.state.clone();
        state.health_registry = Some(Arc::new(registry));

        let turn = Arc::new(crate::services::provider::CancelToken::new());
        if api_opens_late {
            sqlx::query(
                r#"INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
                      status, hosted_execution, instance_id, channel_id, thread_channel_id)
                 SELECT id, provider, 'discord_channel', token, status, '{"state":"bound"}', node, parent, child
                   FROM (VALUES
                     ('local', 'claude', $1, 'turn_active', 'routine-instance', '8540001', '8540011'),
                     ('remote', 'claude', $1, 'disconnected', 'other', '8540002', NULL),
                     ('other-bot', 'claude', 'other', 'turn_active', 'routine-instance', '8540003', NULL),
                     ('other-provider', 'codex', $1, 'turn_active', 'routine-instance', '8540004', NULL)
                   ) AS s(id, provider, token, status, node, parent, child)"#,
            )
            .bind(&shared.token_hash)
            .execute(&f.pool)
            .await
            .unwrap();
        } else {
            let mailbox = shared
                .queue_fixture_parts()
                .0
                .handle(ChannelId::new(8_540_001));
            let started = mailbox.try_start_turn(turn.clone(), UserId::new(1), MessageId::new(11));
            assert!(started.await);
            let persistence =
                QueuePersistenceContext::new(&ProviderKind::Claude, &shared.token_hash, None);
            crate::services::turn_orchestrator::test_support::admit_v2_fixture(
                &mailbox,
                ChannelId::new(8_540_001),
                human(31, 1, "waits through the stop"),
                &persistence,
            )
            .await
            .unwrap();
        }

        let interrupts: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let seen = interrupts.clone();
        let count = move |request: Request<Body>, next: Next| {
            let path = request.uri().path();
            if request.method() == "POST" && path.ends_with("/cancel") {
                seen.lock().unwrap().push(path.to_owned());
            }
            next.run(request)
        };
        let app = conditional_router(state).layer(from_fn(count));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let service = app
            .clone()
            .into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move {
            if api_opens_late {
                drop(listener.accept().await);
            }
            axum::serve(listener, service).await.unwrap()
        });
        tokio::spawn(with_scoped_for_tests(port, None, follow(&shared)));
        Self {
            shared,
            app,
            turn,
            interrupts,
        }
    }

    async fn until(&self, what: &str, holds: impl Fn(&Self) -> bool) {
        let read = async || holds(self).then_some(()).ok_or_else(|| what.to_owned());
        crate::test_support::wait::poll_within(read, WAIT_CAP, what)
            .await
            .unwrap();
    }

    fn holds_starts(&self) -> bool {
        self.shared.restart.input_grants.stopped()
    }

    fn was_interrupted(&self) -> bool {
        self.turn
            .cancelled
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_global_stop_holds_every_node_until_resume_and_leaves_paused_routines_paused_pg() {
    let f = StopFixture::new().await;
    let store = super::helpers::routine_store(&f.state).unwrap();
    let node = StopNode::boot(&f, false).await;
    node.until("an unmarked boot opens", |node| !node.holds_starts())
        .await;
    let call = async |method: &str, path: &str, peer: &str, body: Value| {
        let (status, _, answer) =
            conditional_request(&node.app, method, path, peer, &body.to_string()).await;
        (status, answer)
    };
    let local = "127.0.0.1:1";
    let register = async |fields: Value| {
        let mut body = json!({
            "script_ref": "daily.js", "schedule": "@every 3600s",
            "next_due_at": "2000-01-01T00:00:00Z",
        });
        for (key, value) in fields.as_object().unwrap() {
            body[key] = value.clone();
        }
        let (status, created) = call("POST", "/api/routines", local, body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        created["routine"]["id"].as_str().unwrap().to_string()
    };
    let routine = register(json!({})).await;
    let watch = crate::services::routines::builtin_check::WATCH_PAGE_FOR_TEST.scope("",register(json!({
        "script_ref": "builtin/watch-web", "execution_mode": "channel", "agent_id": "agent-a",
        "wake_on_check": true, "requester_channel_id": "8540001",
        "check_input": {"url": "https://example.com/", "expect": {"status": 200}},
    })))
    .await;
    let off = register(json!({})).await;
    let path = format!("/api/routines/{off}/pause");
    let (status, body) = call("POST", &path, local, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let control =
        async |peer: &str, body: Value| call("POST", "/api/automations/control", peer, body).await;
    let stop = json!({"action": "stop", "scope": "all", "reason": "점검"});
    let (status, body) = control("100.64.0.1:1", stop.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (_, listed) = call("GET", "/api/automations", local, Value::Null).await;
    assert_eq!(listed["global_stop"], Value::Null, "{listed}");

    let (status, stopped) = control(local, stop).await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert_eq!(stopped["global_stop"]["reason"], "점검", "{stopped}");
    node.until("the running turn stops", StopNode::was_interrupted)
        .await;
    let again = json!({"action": "stop", "scope": "all", "reason": "다시"});
    let (_, again) = control(local, again).await;
    assert_eq!(again["global_stop"], stopped["global_stop"]);
    let (_, listed) = call("GET", "/api/automations", local, Value::Null).await;
    assert_eq!(listed["global_stop"], stopped["global_stop"], "{listed}");
    let items = listed["items"].as_array().unwrap();
    let kept = |item: &&Value| item["id"] == "input:8540001:31";
    assert_eq!(items.iter().filter(kept).count(), 1, "{listed}");
    assert!(store.claim_due_runs(10).await.unwrap().is_empty());

    let _hosts = crate::config::session_hosts::force_for_test(Some("routine-instance"), &[]);
    let restarted = StopNode::boot(&f, true).await;
    restarted
        .until("a boot delivers the stop to the recovered thread", |node| {
            node.interrupts
                .lock()
                .unwrap()
                .iter()
                .any(|path| path == "/api/turns/8540011/cancel")
        })
        .await;
    assert!(node.holds_starts() && restarted.holds_starts());
    assert!(store.claim_due_runs(10).await.unwrap().is_empty());

    let resume = json!({"action": "resume", "scope": "all"});
    let (status, resumed) = control(local, resume).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["global_stop"], Value::Null, "{resumed}");
    for (node, target) in [(&node, "8540001"), (&restarted, "8540011")] {
        node.until("resume opens", |node| !node.holds_starts())
            .await;
        let interrupts = node.interrupts.lock().unwrap();
        assert_eq!(*interrupts, [format!("/api/turns/{target}/cancel")]);
    }
    let claimed = store.claim_due_runs(10).await.unwrap().into_iter();
    let claimed: std::collections::BTreeSet<_> = claimed.map(|run| run.routine_id).collect();
    assert_eq!(claimed, [routine, watch].into());
    assert!(store.claim_due_runs(10).await.unwrap().is_empty());
    let rows = rows(&f.pool).await;
    let off = rows.iter().find(|row| row["id"] == off).unwrap();
    assert_eq!(off["status"], "paused");
    f.finish().await;
}

struct OneInput(
    std::sync::Mutex<Option<crate::services::automation::list::LiveInput>>,
    std::sync::atomic::AtomicBool,
);

impl OneInput {
    fn new(live: Option<(crate::services::automation::list::LiveInputKind, &str)>) -> Arc<Self> {
        let live = live.map(
            |(kind, origin)| crate::services::automation::list::LiveInput {
                kind,
                provider: "claude".into(),
                channel_id: 8_540_002,
                parent_channel_id: None,
                message_id: 31,
                user_id: Some("854000000000000001".into()),
                origins: vec![origin.into()],
            },
        );
        Arc::new(Self(std::sync::Mutex::new(live), false.into()))
    }

    fn live(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }
}

#[async_trait::async_trait]
impl crate::services::automation::list::LiveInputs for OneInput {
    async fn live_inputs(
        &self,
        _only: Option<u64>,
    ) -> Result<Vec<crate::services::automation::list::LiveInput>, String> {
        Ok(self.0.lock().unwrap().iter().cloned().collect())
    }

    async fn bot_owners(&self) -> Vec<u64> {
        Vec::new()
    }
}

#[async_trait::async_trait]
impl crate::services::automation::stop::InputStop for OneInput {
    async fn stop(
        &self,
        _node: &str,
        asked: &crate::services::automation::list::LiveInput,
    ) -> Result<crate::services::automation::stop::Stopped, String> {
        use crate::services::automation::list::LiveInputKind::{QueuedInput, Turn};
        let mut live = self.0.lock().unwrap();
        if asked.kind == QueuedInput {
            live.as_mut().unwrap().kind = Turn;
            return Err("not_waiting".into());
        }
        if self.1.swap(true, std::sync::atomic::Ordering::AcqRel) {
            *live = None;
            return Err("no_active_turn".into());
        }
        Ok(("stopped", None))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_input_that_starts_during_its_stop_is_stopped_as_a_turn_pg() {
    use crate::services::automation::list::LiveInputKind::QueuedInput;
    let f = StopFixture::new().await;
    let input = OneInput::new(Some((QueuedInput, "G-1")));
    let result = f.stop(&input, "input:8540002:31").await.unwrap();
    assert_eq!(result["result"], "stopped", "{result}");
    assert!(!input.live());
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delegation_stop_leaves_an_ordinary_turn_with_the_same_origin_running_pg() {
    use crate::services::automation::list::LiveInputKind::Turn;
    let f = StopFixture::new().await;
    let input = OneInput::new(Some((Turn, "G-1")));
    let result = f.stop(&input, "delegation:G-1").await;
    assert!(input.live(), "{result:?}");
    assert_eq!(result, None);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_delegation_without_a_receipt_is_unconfirmed_and_never_wakes_pg() {
    use crate::services::agents::delegation::{
        DelegationTerms, record_target, wake_overdue_delegations,
    };
    let f = StopFixture::new().await;
    let origin = "dlg:8540001:0123456789abcdef:agent-b";
    let metadata = json!({"human_input": {"origin_id": origin}});
    let terms = DelegationTerms {
        requester_agent: Some("agent-a".into()),
        next_check_at_ms: Some(chrono::Utc::now().timestamp_millis() - 1_000),
        ..Default::default()
    };
    record_target(&f.pool, Some(&metadata), 8_540_002, &terms, None)
        .await
        .unwrap();
    let item = format!("delegation:{origin}");
    let result = f.stop(&OneInput::new(None), &item).await.unwrap();
    assert_eq!(wake_overdue_delegations(&f.pool, None).await, Ok(0));
    assert_eq!(result["result"], "unconfirmed", "{result}");
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_stop_still_waits_for_an_open_input_admission_pg() {
    use crate::db::postgres::PooledAdvisoryLock;
    use crate::services::routines::store::INPUT_LOCK;
    let f = StopFixture::new().await;
    let app = conditional_router(f.state.clone());
    let peer = "127.0.0.1:1";
    let store = super::helpers::routine_store(&f.state).unwrap();
    let none = OneInput::new(None);
    for (body, patch) in [
        (json!({"script_ref": "daily.js", "one_shot": true}), None),
        (
            json!({"prompt": "Review notes"}),
            Some(json!({"schedule": null})),
        ),
    ] {
        let mut body = body;
        body["schedule"] = json!("@every 5m");
        body["agent_id"] = json!("agent-a");
        body["execution_mode"] = json!("channel");
        let (status, _, created) =
            conditional_request(&app, "POST", "/api/routines", peer, &body.to_string()).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["routine"]["id"].as_str().unwrap();
        let run = store.claim_run_now(id).await.unwrap().unwrap().run_id;
        let mut admission = format!("routine:{id}:once");
        if let Some(patch) = patch {
            admission = format!("routine:{id}:run:{run}");
            let path = format!("/api/routines/{id}");
            let (status, _, patched) =
                conditional_request(&app, "PATCH", &path, peer, &patch.to_string()).await;
            assert_eq!(status, StatusCode::OK, "{patched}");
        }
        let admission = PooledAdvisoryLock::acquire(&f.pool, INPUT_LOCK, &admission)
            .await
            .unwrap();
        let item = format!("routine:{id}");
        for _ in 0..2 {
            let result = f.stop(&none, &item).await.unwrap();
            assert_eq!(result["result"], "unconfirmed", "{result}");
        }
        admission.unlock().await.unwrap();
        let result = f.stop(&none, &item).await.unwrap();
        assert_eq!(result["result"], "already_ended", "{result}");
    }
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_requester_stop_cancels_an_input_kept_only_on_disk_pg() {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
    use crate::services::turn_orchestrator::{
        ChannelMailboxRegistry, Intervention, InterventionMode, QueuePersistenceContext,
        read_channel_queue,
    };

    let mut f = StopFixture::new().await;
    let shared = make_shared_data_for_tests();
    let registry = crate::services::chat::outbound::registry::new_registry();
    registry.register("claude".into(), shared.clone()).await;
    f.state.health_registry = Some(Arc::new(registry));
    let app = conditional_router(f.state.clone());
    let (user, channel) = (854_000_000_000_000_001, ChannelId::new(8_540_001));
    let waiting = Intervention {
        author_id: UserId::new(user),
        author_is_bot: false,
        message_id: MessageId::new(33),
        queued_generation: crate::services::chat::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(33)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "kept across a restart".into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    };
    let (_, token) = shared.queue_fixture_parts();
    let claude = ProviderKind::Claude;
    let registry = ChannelMailboxRegistry::default();
    let old = registry.handle(channel);
    let persistence = QueuePersistenceContext::new(&claude, token, None);
    crate::services::turn_orchestrator::test_support::admit_v2_fixture(
        &old,
        channel,
        waiting,
        &persistence,
    )
    .await
    .unwrap();
    registry.remove_fixture_for_test(channel);
    assert!(shared.mailbox_peek(channel).is_none());
    let kept = || {
        read_channel_queue(&claude, token, channel)
            .unwrap()
            .unwrap()
    };
    assert_eq!(kept().items.len(), 1);

    let body = json!({
        "action": "stop", "scope": "requester", "requester_user_id": user.to_string(),
    });
    let path = "/api/automations/control";
    let (status, _, stopped) =
        conditional_request(&app, "POST", path, "127.0.0.1:1", &body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert!(kept().items.is_empty(), "{stopped}");
    assert_eq!(
        stopped["results"],
        json!([{"id": "input:8540001:33", "result": "cancelled_before_start"}])
    );
    f.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_display_patch_survives_router_reload_pg() {
    let scripts = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = conditional_state(pool.clone(), scripts.path());
    let dirs = state.config.routines.script_dirs();
    let loader = crate::services::routines::RoutineScriptLoader::new_shared(&dirs).unwrap();
    let load = |description: &Value| {
        let source = format!(
            r#"agentdesk.routines.register({{
            name: "daily", metadata: {{description:{description}}},
            tick() {{ return {{action:"complete"}}; }}
        }});"#
        );
        std::fs::write(scripts.path().join("daily.js"), source).unwrap();
        loader.load_dirs(&dirs).unwrap();
    };
    load(&json!("매일 소식을 확인해요."));
    let app = conditional_router(state);
    let peer = "100.64.0.1:1";
    let create = json!({
        "script_ref": "daily.js", "schedule": "20 * * * *", "description": "  매시 소식을 읽어요.  "
    });
    let (status, _, created) =
        conditional_request(&app, "POST", "/api/routines", peer, &create.to_string()).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        created["routine"]["script_description"],
        "매일 소식을 확인해요."
    );
    assert_eq!(created["routine"]["description"], "매시 소식을 읽어요.");
    let path = format!(
        "/api/routines/{}",
        created["routine"]["id"].as_str().unwrap()
    );
    let (status, _, other) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        peer,
        &json!({"script_ref":"daily.js","schedule":"0 12 * * *"}).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{other}");
    assert_ne!(other["routine"]["id"], created["routine"]["id"]);
    let before = rows(&pool).await;
    for invalid in [
        json!({"name":null}),
        json!({"name":" "}),
        json!({"name":"첫\n줄"}),
        json!({"description":"두\n줄"}),
        json!({"is_test":null}),
    ] {
        assert_eq!(
            conditional_request(&app, "PATCH", &path, peer, &invalid.to_string())
                .await
                .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    for body in [
        json!({"name":"소식 확인"}),
        json!({"description":"매시 20분에 소식을 확인해요.","is_test":true}),
    ] {
        let (status, _, response) =
            conditional_request(&app, "PATCH", &path, peer, &body.to_string()).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["routine"]["name"], "소식 확인");
    }
    assert_eq!(rows(&pool).await, before);
    drop(app);
    let app = conditional_router(conditional_state(pool.clone(), scripts.path()));
    for value in [
        json!("Every hour, read the news."),
        json!(" "),
        json!(42),
        json!("첫\n줄"),
        json!("새 기본 설명"),
    ] {
        load(&value);
        let (status, _, list) = conditional_request(&app, "GET", "/api/routines", peer, "").await;
        assert_eq!(status, StatusCode::OK);
        let routines = list["routines"].as_array().unwrap();
        let find = |id: &Value| routines.iter().find(|r| &r["id"] == id).unwrap();
        let untouched = find(&other["routine"]["id"]);
        assert_eq!(untouched["name"], other["routine"]["name"]);
        assert_eq!(untouched["description"], Value::Null);
        assert_eq!(untouched["is_test"], false);
        let row = find(&created["routine"]["id"]);
        assert_eq!(row["name"], "소식 확인");
        assert_eq!(row["description"], "매시 20분에 소식을 확인해요.");
        assert_eq!(row["is_test"], true);
        assert_eq!(
            row["script_description"],
            if value == "새 기본 설명" || value == "Every hour, read the news." {
                value
            } else {
                Value::Null
            }
        );
    }
    for clear in [Value::Null, json!("  ")] {
        let (status, _, body) = conditional_request(
            &app,
            "PATCH",
            &path,
            peer,
            &json!({"description": clear,"schedule":"0 15 * * 1-5","is_test":false}).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["routine"]["description"], Value::Null);
        assert_eq!(body["routine"]["is_test"], false);
        assert_eq!(body["routine"]["script_description"], "새 기본 설명");
    }
    pool.close().await;
    db.drop().await;
}
