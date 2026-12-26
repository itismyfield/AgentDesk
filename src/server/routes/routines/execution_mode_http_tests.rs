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
async fn routine_modes_accept_channel_and_thread_and_reject_headless_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    let store = super::helpers::routine_store(&state).unwrap();
    let attach = |body: Value| {
        attach_routine(
            State(state.clone()),
            Json(serde_json::from_value(body).unwrap()),
        )
    };

    let refused = attach(json!({"script_ref": "daily.js", "execution_mode": "headless"}))
        .await
        .unwrap_err();
    assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(rows(&pool).await.is_empty());

    for mode in ["thread", "channel", "script"] {
        let (status, _, Json(created)) = attach(json!({
            "script_ref": format!("{mode}.js"), "execution_mode": mode
        }))
        .await
        .unwrap();
        assert_eq!(status, StatusCode::CREATED);
        let id = created["routine"]["id"].as_str().unwrap().to_string();
        assert_eq!(created["routine"]["effective_execution_mode"], mode);
        let refusal = patch_routine(
            State(state.clone()),
            Path(id.clone()),
            Json(serde_json::from_value(json!({"execution_mode": "headless"})).unwrap()),
        )
        .await
        .unwrap_err();
        assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let claimed = store.claim_run_now(&id).await.unwrap().unwrap();
        let recorded_mode: Option<String> = sqlx::query_scalar(
            "SELECT run_spec ->> 'execution_mode' FROM routine_runs WHERE id = $1",
        )
        .bind(&claimed.run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(recorded_mode.as_deref(), Some(mode));
    }
    pool.close().await;
    db.drop().await;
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

#[test]
fn routine_requests_reject_retired_engine_options() {
    for field in [
        "fallback_agent_id",
        "max_retries",
        "execution_strategy",
        "timeout_secs",
        "headless_failure_notice_limit",
        "model",
    ] {
        let body = json!({(field): null});
        assert!(serde_json::from_value::<super::AttachRoutineBody>(body.clone()).is_err());
        assert!(serde_json::from_value::<super::PatchRoutineBody>(body).is_err());
    }
    assert!(
        serde_json::from_value::<super::AttachRoutineBody>(json!({"provider":"antigravity"}))
            .is_ok()
    );
    for field in ["provider", "prompt"] {
        assert!(serde_json::from_value::<super::PatchRoutineBody>(json!({(field):null})).is_err());
    }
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
use crate::services::routines::test_support::run_due_tick;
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
    RoutineBotHttpPort, RoutineBotHttpResult, RoutineInputTarget, RoutineTurnStartOutcome,
    RoutineTurnStartRequest, RoutineTurnStartStatus,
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
}

impl PromptInputProbe {
    fn new(http: Arc<Http>, route: (&'static str, u64, bool)) -> Self {
        Self {
            http,
            route,
            starts: Default::default(),
            notices: Default::default(),
        }
    }
}

impl RoutineBotHttpPort for PromptInputProbe {
    fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, RoutineBotHttpResult> {
        Box::pin(async { Ok(self.http.clone()) })
    }
    fn input_target<'a>(
        &'a self,
        provider: &'a str,
        parent: u64,
        thread: bool,
    ) -> BoxFuture<'a, anyhow::Result<RoutineInputTarget>> {
        Box::pin(async move {
            assert_eq!((provider, parent, thread), self.route);
            Ok(RoutineInputTarget {
                owner_http: self.http.clone(),
            })
        })
    }
    fn post_notice<'a>(
        &'a self,
        _: &'a RoutineInputTarget,
        channel: u64,
        _: String,
    ) -> BoxFuture<'a, anyhow::Result<u64>> {
        Box::pin(async move {
            let mut notices = self.notices.lock().unwrap();
            notices.push(channel);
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

#[tokio::test(flavor = "current_thread")]
async fn prompt_only_schedules_and_delivers_one_shot_verbatim_pg() {
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;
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
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;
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
async fn prompt_without_a_schedule_is_delivered_once_pg() {
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;
    let dir = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let state = conditional_state(pool.clone(), dir.path());
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let due = "2000-01-01T00:00:00Z";
    for (prompt, timing) in [
        ("omitted", json!({"next_due_at":due})),
        (
            "refused repeat",
            json!({"next_due_at":due,"one_shot":false}),
        ),
        ("schedule cleared", json!({"schedule":"@every 10m"})),
    ] {
        let mut body = json!({"agent_id":"prompt-agent","prompt":prompt});
        body.as_object_mut()
            .unwrap()
            .extend(timing.as_object().unwrap().clone());
        let (status, created) = prompt_request(&app, &body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        if timing.get("schedule").is_some() {
            let id = created["routine"]["id"].as_str().unwrap();
            let (status, _, patched) = conditional_request(
                &app,
                "PATCH",
                &format!("/api/routines/{id}"),
                "100.64.0.1:1",
                &json!({"schedule":null,"next_due_at":due}).to_string(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{patched}");
        }
    }
    let loader = RoutineScriptLoader::new().unwrap();
    let mock = MockDiscord::start().await;
    let port = PromptInputProbe::new(mock.http.clone(), ("claude", PROMPT_CLAUDE, false));
    for _ in 0..2 {
        run_due_tick(&store, &loader, Some(&port), None, 3, false)
            .await
            .unwrap();
    }
    let mut delivered: Vec<_> = (port.starts.lock().unwrap().iter())
        .map(|input| input.prompt.clone())
        .collect();
    delivered.sort();
    assert_eq!(delivered, ["omitted", "refused repeat", "schedule cleared"]);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn prompt_rescheduled_during_a_run_is_delivered_at_the_new_time_pg() {
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;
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
async fn prompt_conflicting_fields_and_over_limit_leave_no_routine_pg() {
    let dir = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let app = conditional_router(conditional_state(pool.clone(), dir.path()));
    let base = json!({"agent_id":"prompt-agent","prompt":"Review notes","schedule":"@every 10m"});
    for (field, value) in [
        ("script_ref", json!("daily.js")),
        ("runner", json!({"kind":"quickjs"})),
        ("check_input", json!({})),
        ("wake_on_check", json!(false)),
        ("wake_on_check", json!(true)),
        ("hook", json!(false)),
        ("hook", json!(true)),
        ("execution_mode", json!("script")),
    ] {
        let mut body = base.clone();
        body[field] = value;
        let (status, response) = prompt_request(&app, &body).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{field}: {response}"
        );
        assert!(
            response["error"].as_str().unwrap().contains(field),
            "{response}"
        );
    }
    let mut missing_agent = base.clone();
    missing_agent.as_object_mut().unwrap().remove("agent_id");
    let mut missing_due = base.clone();
    missing_due.as_object_mut().unwrap().remove("schedule");
    let mut blank = base.clone();
    blank["prompt"] = json!(" \n ");
    let mut long = base.clone();
    long["prompt"] = json!("x".repeat(8193));
    let direct = json!({"agent_id":"prompt-agent","script_ref":"builtin/prompt","execution_mode":"channel","check_input":{"prompt":"Review notes"},"schedule":"@every 10m"});
    let oversized_watch = json!({"agent_id":"prompt-agent","name":"Review notice","script_ref":"builtin/watch-web","execution_mode":"channel","schedule":"@every 10m","wake_on_check":true,"check_input":{"url":"https://example.invalid/notice","expect":{"contains":"x".repeat(2048)}}});
    for (body, why) in [
        (missing_agent, "agent_id"),
        (missing_due, "schedule"),
        (blank, "blank"),
        (long, "8 KiB"),
        (direct, "use prompt"),
        (oversized_watch, "2 KiB"),
    ] {
        let (status, response) = prompt_request(&app, &body).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{why}: {response}"
        );
        assert!(
            response["error"].as_str().unwrap().contains(why),
            "{response}"
        );
    }
    assert!(rows(&pool).await.is_empty());
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn prompt_provider_channel_is_verified_and_thread_uses_that_parent_pg() {
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;
    let dir = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    prompt_agent(&pool).await;
    let state = conditional_state(pool.clone(), dir.path());
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let mut body = json!({"agent_id":"prompt-agent","prompt":"Review checklist","schedule":"@every 10m","execution_mode":"thread","provider":"codex"});
    let (status, refused) = prompt_request(&app, &body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(
        refused["error"],
        "agent prompt-agent has no codex provider channel for this routine"
    );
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
    let claimed = store.claim_run_now(id).await.unwrap().unwrap();
    let mock=MockDiscord::start_with(Arc::new(|method,path| {
        if *method == axum::http::Method::POST && path == format!("/api/v10/channels/{PROMPT_AGY}/threads") {
            Some((200,json!({"id":PROMPT_THREAD.to_string(),"type":11,"name":"Review checklist","guild_id":"1234","parent_id":PROMPT_AGY.to_string()})))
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
        "pause" => pause_routine(s, p).await.map(ok),
        "resume" => resume_routine(s, p, Json(Default::default())).await.map(ok),
        "resume_at" => {
            let due = json!({"next_due_at": "2999-01-01T00:00:00Z"});
            let body = Json(serde_json::from_value(due).unwrap());
            resume_routine(s, p, body).await.map(ok)
        }
        "detach" => detach_routine(s, p).await.map(ok),
        _ => unreachable!("{name}"),
    };
    let (status, Json(body)) = result.unwrap_or_else(|error| error.into_json_response());
    (status, body)
}

#[tokio::test(flavor = "current_thread")]
async fn routine_controls_answer_missing_conflict_success_and_missing_pool_pg() {
    use crate::services::routines::provider_choice::{
        AgentProviderChannels, ProviderChoice, ProviderRouteError,
    };
    use crate::services::routines::store::RoutinePatch;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    let (_, _, Json(created)) = attach_routine(
        State(state.clone()),
        Json(serde_json::from_value(json!({"script_ref": "migrated-launchd/daily.js"})).unwrap()),
    )
    .await
    .expect("attach");
    let id = created["routine"]["id"].as_str().unwrap().to_string();
    let rid = id.as_str();
    let store = super::helpers::routine_store(&state).unwrap();
    let raced = store
        .patch_routine(
            rid,
            RoutinePatch {
                headless_failure_notice_limit: Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    let (status, Json(body)) = super::responses::definition_store_error(raced).into_json_response();
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "conflict");

    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc) VALUES
         ('agent not found', 'first', 'claude', '6038771'),
         ('agent-invalid', 'second', 'claude', '6038771'),
         ('no-channel', 'third', 'claude', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(
        AgentProviderChannels::load(&pool, "absent-agent").await,
        Err(ProviderRouteError::AgentNotFound(_))
    ));
    let unconfigured = AgentProviderChannels::load(&pool, "no-channel")
        .await
        .unwrap();
    assert!(matches!(
        unconfigured.route("no-channel", &ProviderChoice::default()),
        Err(ProviderRouteError::NotConfigured(_))
    ));
    let codex = ProviderChoice {
        provider: Some("codex".into()),
        model: None,
    };
    for agent in ["agent not found", "agent-invalid"] {
        let channels = AgentProviderChannels::load(&pool, agent).await.unwrap();
        let error = channels.route(agent, &codex).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("agent {agent} has no codex provider channel for this routine")
        );
        assert!(matches!(
            error,
            ProviderRouteError::MissingProviderChannel(_)
        ));
    }

    let missing = "missing-routine";
    for (name, target, status, error) in [
        ("pause", missing, 404, "enabled routine {t} not found"),
        ("resume", missing, 404, "paused routine {t} not found"),
        (
            "detach",
            missing,
            409,
            "routine {t} is missing, already detached, or currently running",
        ),
        ("pause", rid, 200, ""),
        ("pause", rid, 200, ""),
        (
            "resume",
            rid,
            409,
            "next_due_at required to resume schedule-less routine",
        ),
        ("resume_at", rid, 200, ""),
        ("detach", rid, 200, ""),
    ] {
        let (actual, body) = control(&state, name, target).await;
        assert_eq!(actual.as_u16(), status, "{name} {target}: {body}");
        let expected = match status {
            200 => json!({"ok": true, "routine_id": target}),
            _ => json!({
                "code": if status == 404 { "not_found" } else { "conflict" },
                "error": error.replace("{t}", target),
            }),
        };
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(&body[key], value, "{name} {target}: {body}");
        }
    }

    let app = conditional_router(state.clone());
    for operation in ["reset", "kill"] {
        let path = format!("/api/routines/{id}/session/{operation}");
        let (status, _, _) = conditional_request(&app, "POST", &path, "127.0.0.1:1", "{}").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{operation}");
    }

    let mut no_pool = state.clone();
    no_pool.pg_pool = None;
    for name in ["pause", "resume", "detach"] {
        let (status, body) = control(&no_pool, name, &id).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{name}: {body}");
        assert_eq!(body["code"], "database", "{name}: {body}");
    }
    let constraint_name = "routines_execution_mode_check";
    pool.close().await;
    let failed = store
        .patch_routine(constraint_name, Default::default())
        .await
        .unwrap_err();
    let (status, Json(body)) =
        super::responses::definition_store_error(failed).into_json_response();
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["code"], "database");
    let (status, _, body) = conditional_request(
        &app,
        "POST",
        &format!("/api/routines/{constraint_name}/resume"),
        "127.0.0.1:1",
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["code"], "database");
    db.drop().await;
}

async fn get_view(state: &AppState, id: &str) -> Value {
    let store = super::helpers::routine_store(state).unwrap();
    let routine = store.get_routine(id).await.unwrap().expect("routine row");
    super::responses::routine_view(&state.config.routines, &store, routine)
        .await
        .expect("routine view")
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

    let (status, _, metrics) =
        conditional_request(&app, "GET", "/api/routines/metrics", peer, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(metrics["metrics"]["routines_paused"], 1);
    assert_eq!(metrics["filters"], json!({"agent_id":null,"since":null}));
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
async fn quickjs_routine_view_hides_retired_engine_options_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    sqlx::query(
        "INSERT INTO routines (id, script_ref, name, status, execution_strategy, created_at, updated_at)
         VALUES ('golden', 'daily.js', 'daily', 'enabled', 'fresh',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let expected = json!({
        "agent_id": null, "checkpoint": null, "created_at": "2026-01-01T00:00:00Z",
        "discord_thread_id": null, "effective_execution_mode": "thread",
        "execution_compatibility": "legacy_fresh", "execution_mode": null, "expires_at": null,
        "id": "golden", "in_flight_run_id": null, "last_result": null, "last_run_at": null,
        "description": null, "is_test": false, "script_description": null,
        "schedule_timezone": state.config.routines.default_timezone,
        "name": "daily", "next_due_at": null, "one_shot": false, "pause_reason": null,
        "post_prompt": true, "source_message_url": null,
        "runner": {"kind": "quickjs", "script_ref": "daily.js"}, "schedule": null,
        "script_ref": "daily.js", "status": "enabled",
        "updated_at": "2026-01-01T00:00:00Z", "wake_on_check": false,
    });
    assert_eq!(get_view(&state, "golden").await, expected);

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
    use crate::services::discord::pg_wakeup::{Topic, subscribe};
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

#[tokio::test(flavor = "current_thread")]
async fn wake_check_rejects_shell_text_and_manual_or_hook_activation_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc)
         VALUES ('watch-agent', 'Watch Agent', 'claude', '8484002')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let state = conditional_state(pool.clone(), scripts.path());
    let app = conditional_router(state);
    let peer = "100.64.0.1:1";
    let (status, _, _) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        peer,
        r#"{"agent_id":"watch-agent","wake_on_check":true,"command":"printf invalid"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _, _) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        peer,
        r#"{"agent_id":"watch-agent","script_ref":"watch.js","wake_on_check":true,"hook":true}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _, created) = conditional_request(
        &app, "POST", "/api/routines", peer,
        r#"{"agent_id":"watch-agent","script_ref":"watch.js","wake_on_check":true,"one_shot":true,"expires_at":"2100-01-01T00:00:00Z"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["routine"]["wake_on_check"], true);
    assert_eq!(created["routine"]["one_shot"], true);
    let id = created["routine"]["id"].as_str().unwrap();
    let (status, _, _) = conditional_request(
        &app,
        "POST",
        &format!("/api/routines/{id}/run-now"),
        peer,
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM routine_runs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
mod placement {
    use super::*;
    use crate::server::routine_runtime::is_local_routine;
    use crate::services::cluster::intake_router_hook::owner_record::snapshot::tests::Fixture;
    use crate::services::cluster::node_registry::ClusterRuntime;
    use crate::services::discord::health::{HealthRegistry, register_inject_runtime};
    use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override};

    #[tokio::test]
    async fn manual_placement_pg() {
        exercise("channel", false, true).await;
    }

    #[tokio::test]
    async fn webhook_placement_pg() {
        exercise("thread", true, true).await;
    }

    #[tokio::test]
    async fn gateway_default_placement_pg() {
        exercise("channel", false, false).await;
    }

    #[tokio::test]
    async fn routine_unavailable_node_records_disposition() {
        let _live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let f = Fixture::new("8484031").await;
        let scripts = tempfile::tempdir().unwrap();
        let registry = Arc::new(HealthRegistry::new());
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
            crate::services::discord::routine_gateway_for_test(&f.pool, &bot.token_hash).await;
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
        let registry = HealthRegistry::new();
        register_inject_runtime(&registry, &[8484052], None).await;
        let owner = register_inject_runtime(&registry, &[8484051], None).await;
        let alternate = crate::services::discord::health::register_inject_runtime_for_provider(
            &registry,
            &[8484053],
            None,
            crate::services::provider::ProviderKind::Antigravity,
        )
        .await;
        let gateway =
            crate::services::discord::routine_gateway_for_test(&f.pool, &owner.token_hash).await;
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

    #[tokio::test]
    async fn every_node_leaves_a_routine_waiting_off_its_channel_home_pg() {
        let _live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let f = Fixture::new("8484041").await;
        let registry = Arc::new(HealthRegistry::new());
        let bot = register_inject_runtime(&registry, &[8484041], None).await;
        let mut config: crate::config::Config = serde_json::from_value(json!({
            "server": {},
            "cluster": {"enabled": true, "gateway_preferred_instance_id": "mac-b",
                "intake_routing": {"enabled": true, "mode": "enforce"}},
            "agents": [{"id": "custody-agent", "name": "fixture",
                "channels": {"claude": {"id": f.channel, "runtime": "tui"}}}],
        }))
        .unwrap();
        sqlx::query("UPDATE worker_nodes SET process_id=$1, effective_role=CASE WHEN instance_id='mac-b' THEN 'hub' ELSE 'worker' END")
            .bind(i64::from(std::process::id())).execute(&f.pool).await.unwrap();
        sqlx::raw_sql("UPDATE agents SET discord_channel_cc=discord_channel_id WHERE id='custody-agent';
             INSERT INTO routines (id, agent_id, name, script_ref, execution_mode, status, next_due_at)
             VALUES ('off-home', 'custody-agent', 'off-home', 'run.js', 'thread', 'enabled', '2000-01-01')")
            .execute(&f.pool).await.unwrap();
        config.cluster.instance_id = Some("mac-b".into());
        crate::config_live_reload::install(config.clone());
        let gateway =
            crate::services::discord::routine_gateway_for_test(&f.pool, &bot.token_hash).await;
        let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
            Arc::new(f.pool.clone()),
            "Asia/Seoul",
            1024,
        );
        for (node, homed, expected) in [("mac-b", true, 0), ("mac-a", true, 0), ("mac-a", false, 1)]
        {
            config.cluster.instance_id = Some(node.into());
            crate::config_live_reload::install(config.clone());
            let _boot =
                homed.then(|| test_override::force_boot(BootChannels::validate(&config).unwrap()));
            let cluster = ClusterRuntime::test_node(node, node == "mac-b");
            let local = |candidate| is_local_routine(&store, &cluster, Some(&registry), candidate);
            let claimed = store.claim_placed_due_runs(1, local).await.unwrap();
            assert_eq!(claimed.len(), expected, "{node} with a mac-b home: {homed}");
        }
        gateway.unlock().await.unwrap();
        f.finish().await;
    }

    async fn exercise(mode: &str, hook: bool, assigned: bool) {
        let _live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let f = Fixture::new("8484012").await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let _loopback = allow_loopback_for_test(address);
        let origin = format!("http://{address}");
        let scripts = tempfile::tempdir().unwrap();
        let remote = tempfile::tempdir().unwrap();
        std::fs::write(
            scripts.path().join("run.js"),
            r#"agentdesk.routines.register({
            name:"run",metadata:{hook:true},tick(){return {action:"skip",reason:"wrong node"};}
        });"#,
        )
        .unwrap();
        std::fs::write(remote.path().join("run.js"), r#"agentdesk.routines.register({
            name:"run",metadata:{hook:true},tick(ctx){
                if(ctx.trigger?.source==="hook" && (ctx.trigger.deliveryId!=="delivery-A" || ctx.trigger.body.value!==42))
                    throw new Error("bad delivery");
                return {action:"complete"};
            }
        });"#).unwrap();
        let mut state = conditional_state(f.pool.clone(), scripts.path());
        state.cluster_instance_id = Some("mac-b".into());
        let config = Arc::make_mut(&mut state.config);
        config.server.auth_token = Some("routine-fixture".into());
        config.cluster.enabled = true;
        config.cluster.instance_id = state.cluster_instance_id.clone();
        config.cluster.intake_routing.enabled = true;
        config.cluster.intake_routing.mode = crate::config::ClusterIntakeRoutingMode::Enforce;
        config.cluster.nodes.insert(
            "mac-a".into(),
            crate::config::ClusterNodeConfig {
                trusted_forward_origin: Some(origin.clone()),
                allow_private_forwarding: true,
                allow_insecure_http_forwarding: true,
                ..Default::default()
            },
        );
        crate::config_live_reload::install(config.clone());
        sqlx::query("UPDATE worker_nodes SET process_id=$1, capabilities=capabilities || $2, effective_role=CASE WHEN instance_id=$3 THEN 'hub' ELSE 'worker' END")
            .bind(i64::from(std::process::id()))
            .bind(json!({"agentdesk_api":{"base_url":origin,"session_forwarding":true}}))
            .bind(if assigned { "mac-b" } else { "mac-a" })
            .execute(&f.pool).await.unwrap();
        sqlx::query("UPDATE agents SET discord_channel_cc=discord_channel_id,default_execution_node_id=$1 WHERE id='custody-agent'")
            .bind(assigned.then_some("mac-a")).execute(&f.pool).await.unwrap();
        let registry = Arc::new(HealthRegistry::new());
        let bot = register_inject_runtime(&registry, &[8484012], None).await;
        if mode == "thread" {
            use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
            f.home(&OwnerIdentity::new("claude", &f.channel), Some("mac-b"))
                .await;
        }
        let gateway =
            || crate::services::discord::routine_gateway_for_test(&f.pool, &bot.token_hash);
        state.health_registry = Some(registry.clone());
        let store = super::super::helpers::routine_store(&state).unwrap();
        let mut worker = state.clone();
        worker.cluster_instance_id = Some("mac-a".into());
        let cfg = Arc::make_mut(&mut worker.config);
        cfg.cluster.instance_id = worker.cluster_instance_id.clone();
        cfg.routines.dir = remote.path().into();
        let local_origin = format!("http://localhost:{}", state.config.server.port);
        let direct = conditional_router(state.clone());
        let app = conditional_router(state).layer(axum::middleware::map_request(
            |mut request: Request<Body>| async move {
                if !request.uri().path().contains("/hook/") {
                    request.headers_mut().insert(
                        header::AUTHORIZATION,
                        "Bearer routine-fixture".parse().unwrap(),
                    );
                }
                request
            },
        ));
        let peer = "100.64.0.1:1";
        let (status,_,created) = conditional_request(&app,"POST","/api/routines",peer,
            &json!({"agent_id":"custody-agent","execution_mode":mode,"script_ref":"run.js","hook":hook,"next_due_at":"2000-01-01T00:00:00Z"}).to_string()).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["routine"]["id"].as_str().unwrap();
        if assigned {
            let service =
                conditional_router(worker).into_make_service_with_connect_info::<SocketAddr>();
            let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
            let path = if hook {
                created["hook"]["path"].as_str().unwrap().to_owned()
            } else {
                format!("/api/routines/{id}/run-now")
            };
            let send = || conditional_request(&app, "POST", &path, peer, r#"{"value":42}"#);
            assert_eq!(send().await.0, StatusCode::CONFLICT);
            let runs: i64 =
                sqlx::query_scalar("SELECT count(*) FROM routine_runs WHERE routine_id=$1")
                    .bind(id)
                    .fetch_one(&f.pool)
                    .await
                    .unwrap();
            assert_eq!(runs, 0);
            let lease = gateway().await;
            let (status, _, result) = send().await;
            assert_eq!(status, StatusCode::OK, "{result}");
            let outcome = if hook { &result } else { &result["outcome"] };
            assert_eq!(outcome["action"], "complete", "{result}");
            if hook {
                assert_eq!(send().await.2["reason"], "duplicate_delivery");
            }
            let audits: Vec<(String, String)> = sqlx::query_as("SELECT actor, entity_id FROM audit_logs WHERE action = 'run_now' AND detail->>'routine_id' = $1").bind(id).fetch_all(&f.pool).await.unwrap();
            if hook {
                assert!(audits.is_empty());
            } else {
                assert_eq!(audits, vec![("api:server-admin".into(), f.channel.clone())]);
                let request = Request::post(&path)
                    .header(header::ORIGIN, local_origin)
                    .header("x-agentdesk-origin-server-admin", "1")
                    .extension(ConnectInfo("127.0.0.1:1".parse::<SocketAddr>().unwrap()))
                    .body(Body::empty())
                    .unwrap();
                let response = direct.oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let rows: Vec<String> = sqlx::query_scalar("SELECT actor FROM audit_logs WHERE action='run_now' AND detail->>'routine_id'=$1 ORDER BY id").bind(id).fetch_all(&f.pool).await.unwrap();
                assert_eq!(rows, ["api:server-admin", "api:unauthenticated"]);
            }
            server.abort();
            lease.unlock().await.unwrap();
        } else {
            let lease = gateway().await;
            for (node, expected) in [("mac-a", 0), ("mac-b", 1)] {
                let cluster = ClusterRuntime::test_node(node, node == "mac-a");
                let claimed = store
                    .claim_placed_due_runs(1, |candidate| {
                        is_local_routine(&store, &cluster, Some(&registry), candidate)
                    })
                    .await
                    .unwrap();
                assert_eq!(claimed.len(), expected, "{node}");
            }
            lease.unlock().await.unwrap();
        }
        f.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn automations_isolate_requesters_and_stop_leaves_nothing_live_pg() {
    use crate::services::discord::{health::HealthRegistry, make_shared_data_for_tests};
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::{
        Intervention, InterventionMode, QueuePersistenceContext,
    };
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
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
    let registry = HealthRegistry::new();
    registry.register("claude".into(), shared.clone()).await;
    let mut state = conditional_state(pool.clone(), root.path());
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
        queued_generation: crate::services::discord::runtime_store::process_generation(),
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
    let (watch_a, _) = register(watch("agent-a", "8540001")).await;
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
    let (watch_b, _) = register(watch("agent-b", "8540002")).await;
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
    _env: crate::config::TestEnvVarGuard,
    _root: tempfile::TempDir,
}

impl StopFixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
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
            state: conditional_state(pool.clone(), root.path()),
            pool,
            db,
            _env: env,
            _root: root,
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
    shared: Arc<crate::services::discord::SharedData>,
    app: Router,
    turn: Arc<crate::services::provider::CancelToken>,
    interrupts: Arc<std::sync::Mutex<Vec<String>>>,
}

impl StopNode {
    async fn boot(f: &StopFixture, api_opens_late: bool) -> Self {
        use crate::services::discord::health::HealthRegistry;
        use crate::services::discord::internal_api::with_scoped_for_tests;
        use crate::services::provider::ProviderKind;
        use crate::services::turn_orchestrator::QueuePersistenceContext;
        use crate::services::turn_orchestrator::queued_head::root_test_support::human;
        use adk_discord::services::discord::global_stop::follow;
        use axum::middleware::{Next, from_fn};
        use poise::serenity_prelude::{ChannelId, MessageId, UserId};
        use std::sync::atomic::Ordering::SeqCst;

        let pool = Some(f.pool.clone());
        let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool);
        if api_opens_late {
            Arc::get_mut(&mut shared).unwrap().token_hash = "global-stop-second-node".into();
        }
        shared.restart.reconcile_done.store(true, SeqCst);
        let registry = HealthRegistry::new();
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
    let watch = register(json!({
        "script_ref": "builtin/watch-web", "execution_mode": "channel", "agent_id": "agent-a",
        "wake_on_check": true, "requester_channel_id": "8540001",
        "check_input": {"url": "https://example.com/", "expect": {"status": 200}},
    }))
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

struct OneInput(std::sync::Mutex<Option<crate::services::automation::list::LiveInput>>);

impl OneInput {
    fn new(live: Option<(crate::services::automation::list::LiveInputKind, &str)>) -> Arc<Self> {
        let live = live.map(
            |(kind, origin)| crate::services::automation::list::LiveInput {
                kind,
                provider: "claude".into(),
                channel_id: 8_540_002,
                message_id: 31,
                user_id: Some("854000000000000001".into()),
                origins: vec![origin.into()],
            },
        );
        Arc::new(Self(std::sync::Mutex::new(live)))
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
    ) -> Result<&'static str, String> {
        use crate::services::automation::list::LiveInputKind::{QueuedInput, Turn};
        let mut live = self.0.lock().unwrap();
        if asked.kind == QueuedInput {
            live.as_mut().unwrap().kind = Turn;
            return Err("not_waiting".into());
        }
        *live = None;
        Ok("stopped")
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
    use crate::services::discord::{health::HealthRegistry, make_shared_data_for_tests};
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::{
        ChannelMailboxRegistry, Intervention, InterventionMode, QueuePersistenceContext,
        read_channel_queue,
    };
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    let mut f = StopFixture::new().await;
    let shared = make_shared_data_for_tests();
    let registry = HealthRegistry::new();
    registry.register("claude".into(), shared.clone()).await;
    f.state.health_registry = Some(Arc::new(registry));
    let app = conditional_router(f.state.clone());
    let (user, channel) = (854_000_000_000_000_001, ChannelId::new(8_540_001));
    let waiting = Intervention {
        author_id: UserId::new(user),
        author_is_bot: false,
        message_id: MessageId::new(33),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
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
        json!("English"),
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
            if value == "새 기본 설명" {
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
