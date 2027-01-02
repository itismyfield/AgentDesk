use super::*;
use crate::config::{Config, decision_gate::DecisionGateConfig};
use crate::services::decision_gate::DecisionGate;
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    response::IntoResponse,
    routing::post,
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn state(root: &std::path::Path) -> AppState {
    let mut config = crate::config::Config::default();
    config.data.dir = root.join("data");
    AppState {
        config: Arc::new(config),
        pg_pool: None,
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: None,
    }
}

async fn assert_list_agents_db_error(pool: Option<sqlx::PgPool>, status: StatusCode) {
    let root = tempfile::tempdir().unwrap();
    let mut state = state(root.path());
    state.pg_pool = pool;
    let app = Router::new().nest(
        "/api",
        domains::agents::router(state.clone()).with_state(state),
    );
    let response = app
        .oneshot(Request::get("/api/agents").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), status);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["code"], "database");
}

#[tokio::test]
async fn list_agents_last_talk_is_opt_in_and_filters_automated_turns_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(
        r#"INSERT INTO agents (id, name) VALUES ('quiet','Quiet'), ('auto-only','Auto'), ('past','Past'), ('live','Live');
           INSERT INTO turns (turn_id, agent_id, channel_id, thread_id, consumed_origin_ids, started_at, finished_at)
           SELECT id, agent, '42', '43', ARRAY[origin], now() - age, now() - age
             FROM (VALUES
               ('older','past','dlg:discord:42:3#delivered',interval '100 days'),
               ('notice','past','decision-result:1',interval '99 days'),
               ('job','auto-only','routine:daily:once',interval '1 hour'),
               ('request','auto-only','dlg:42:0123456789abcdef:worker',interval '2 hours'),
               ('ref','auto-only','dlg:ref:' || repeat('b',64),interval '3 hours'),
               ('question','live','discord:42:4',interval '1 minute')
             ) AS inputs(id,agent,origin,age);
           INSERT INTO session_transcripts (turn_id,user_message,assistant_message,created_at)
           SELECT turn_id, 'routine:daily:once', CASE WHEN turn_id = 'question' THEN '' ELSE repeat('한',201) END, finished_at
             FROM turns;"#,
    )
    .execute(&pool)
    .await
    .unwrap();
    crate::db::turns::archive_turns(&pool, 90).await.unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut state = state(root.path());
    state.pg_pool = Some(pool.clone());
    let app = Router::new().nest(
        "/api",
        domains::agents::router(state.clone()).with_state(state),
    );
    for uri in ["/api/agents", "/api/agents?last_talk=1"] {
        let response = app
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let agents = body["agents"].as_array().unwrap();
        if uri == "/api/agents" {
            assert!(agents.iter().all(|a| a.get("last_talk").is_none()));
            continue;
        }
        let talk = |id: &str| {
            agents
                .iter()
                .find(|a| a["id"] == id)
                .unwrap()
                .get("last_talk")
                .unwrap()
        };
        assert!(talk("quiet").is_null());
        assert!(talk("auto-only").is_null());
        assert_eq!(talk("past")["role"], "assistant");
        assert_eq!(talk("past")["text"], "한".repeat(200));
        assert_eq!(talk("past")["channel_id"], "43");
        let at = chrono::DateTime::parse_from_rfc3339(talk("past")["created_at"].as_str().unwrap())
            .unwrap();
        assert!(at < chrono::Utc::now() - chrono::Duration::days(99));
        assert_eq!(talk("live")["role"], "user");
        assert_eq!(talk("live")["text"], "routine:daily:once");
    }
    drop(app);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn list_agents_returns_503_without_a_pool() {
    assert_list_agents_db_error(None, StatusCode::SERVICE_UNAVAILABLE).await;
}

#[tokio::test]
async fn list_agents_returns_500_when_the_query_fails() {
    let pool = sqlx::PgPool::connect_lazy("postgres://unused@127.0.0.1:1/unused").unwrap();
    pool.close().await;
    assert_list_agents_db_error(Some(pool), StatusCode::INTERNAL_SERVER_ERROR).await;
}

#[tokio::test]
async fn create_rejects_invalid_ids_before_database_access() {
    let root = tempfile::tempdir().unwrap();
    let state = state(root.path());
    for id in [
        "auto", "", ".", "..", "../bad", "a/b", "a\\b", "a.b", "a b", "한글", "a\0b",
    ] {
        let body = serde_json::from_value(serde_json::json!({"id": id, "name": "test"})).unwrap();
        let response = agents_crud::create_agent(State(state.clone()), Json(body))
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{id:?}");
    }
}

#[tokio::test]
async fn existing_agent_ids_reach_lookup_and_new_duplicate_ids_stay_validated() {
    let root = tempfile::tempdir().unwrap();
    let state = state(root.path());
    for id in ["../bad", "a/b", "a\\b", ".", ".."] {
        let response = agents_crud::get_agent(State(state.clone()), Path(id.to_string()))
            .await
            .into_response();
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "get {id}"
        );
        let body = serde_json::from_value(serde_json::json!({"prompt_content": "test"})).unwrap();
        let response =
            agents_crud::update_agent(State(state.clone()), Path(id.to_string()), Json(body))
                .await
                .into_response();
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "update {id}"
        );
        let body = serde_json::from_value(
            serde_json::json!({"new_agent_id": "valid", "channel_id": "123"}),
        )
        .unwrap();
        let response =
            agents_crud::duplicate_agent(State(state.clone()), Path(id.to_string()), Json(body))
                .await
                .into_response();
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "duplicate {id}"
        );
        let response = agents_crud::delete_agent(State(state.clone()), Path(id.to_string()))
            .await
            .into_response();
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "delete {id}"
        );
        let body = serde_json::from_value(serde_json::json!({
            "new_agent_id": id, "channel_id": "123"
        }))
        .unwrap();
        let response = agents_crud::duplicate_agent(
            State(state.clone()),
            Path("valid-source".into()),
            Json(body),
        )
        .await
        .into_response();
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "duplicate target {id}"
        );
    }
}

#[cfg(unix)]
struct ManagedPromptFixture {
    parent: tempfile::TempDir,
    db: crate::db::dispatch_test_db::DispatchPostgresTestDb,
    state: AppState,
    prompt: std::path::PathBuf,
    vault: std::path::PathBuf,
}

#[cfg(unix)]
impl ManagedPromptFixture {
    async fn new(department: Option<&str>) -> Self {
        let parent = tempfile::tempdir().unwrap();
        let runtime = crate::config::runtime_root().unwrap();
        let vault = parent.path().join("vault/x.prompt.md");
        let prompt = runtime.join("config/agents/x.prompt.md");
        std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(&vault, "vault prompt 한글").unwrap();
        std::os::unix::fs::symlink(&vault, &prompt).unwrap();
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "managed_prompt",
            "managed prompt API fixture",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let mut state = state(&runtime);
        let config = Arc::make_mut(&mut state.config);
        config.agents.push(
            serde_json::from_value(serde_json::json!({
                "id": "x", "name": "Source", "provider": "claude", "department": department,
                "channels": {"claude": {"id": "101", "prompt_file": prompt.display().to_string()}}
            }))
            .unwrap(),
        );
        crate::config::save_to_path(&crate::runtime_layout::config_file_path(&runtime), config)
            .unwrap();
        sqlx::query(
            "INSERT INTO agents (id, name, provider, department) VALUES ('x', 'Source', 'claude', $1)",
        )
        .bind(department)
        .execute(&pool)
        .await
        .unwrap();
        state.pg_pool = Some(pool);
        Self {
            parent,
            db,
            state,
            prompt,
            vault,
        }
    }

    async fn finish(self) {
        self.state.pg_pool_ref().unwrap().close().await;
        self.db.drop().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn duplicate_copies_managed_vault_prompt_symlink_pg() {
    let fixture = ManagedPromptFixture::new(None).await;
    let body = serde_json::from_value(serde_json::json!({
        "new_agent_id": "copy-agent", "channel_id": "303"
    }))
    .unwrap();
    let response =
        agents_crud::duplicate_agent(State(fixture.state.clone()), Path("x".into()), Json(body))
            .await;
    let (status, Json(result)) = response.unwrap();
    let result = serde_json::json!(result);
    assert_eq!(status, StatusCode::CREATED, "{result}");
    assert_eq!(result["ok"], true);
    let copied = fixture
        .prompt
        .parent()
        .unwrap()
        .join("copy-agent/IDENTITY.md");
    assert_eq!(
        std::fs::read(copied).unwrap(),
        std::fs::read(&fixture.vault).unwrap()
    );
    fixture.finish().await;
}

#[tokio::test]
async fn legacy_agent_rows_support_get_update_delete_without_prompt_paths_pg() {
    let root = crate::config::runtime_root().unwrap();
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "legacy_agent",
        "legacy agent CRUD",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let mut state = state(&root);
    state.pg_pool = Some(pool.clone());
    let ids = ["legacy.agent", "요리사", "../legacy"];
    let mut config = Config::default();
    config.agents = serde_json::from_value(json!(
        ids.map(|id| json!({"id": id, "name": "Legacy", "provider": "claude"}))
    ))
    .unwrap();
    config.discord.secretary_channels = vec!["7340001".into()];
    config.agents.extend(
        serde_json::from_value::<Vec<_>>(json!([
            {"id": "desk", "name": "Desk", "provider": "codex",
             "channels": {"codex": {"id": "7340001", "name": "desk-room"}}},
            {"id": "hidden", "name": "Hidden", "provider": "claude", "peer_directory": false, "peer_keywords": ["호칭:숨은섬"]},
            {"id": "desk-alias", "name": "Desk Alias", "kind": "secretary", "provider": "claude", "peer_keywords": ["notes", "호칭:달연못"]},
            {"id": "plain", "name": "Plain", "provider": "claude", "peer_keywords": ["minutes"]}
        ]))
        .unwrap(),
    );
    crate::config::save_to_path(&crate::runtime_layout::config_file_path(&root), &config).unwrap();
    crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
        .await
        .unwrap();
    sqlx::query("UPDATE agents SET discord_channel_id = NULL, discord_channel_cdx = 'desk-room' WHERE id = 'desk'")
        .execute(&pool)
        .await
        .unwrap();
    let (_, Json(list)) = agents_crud::list_agents(
        State(state.clone()),
        axum::extract::Query(Default::default()),
    )
    .await
    .unwrap();
    let list = json!(list);
    for (id, keywords) in [
        ("desk", Value::Null),
        ("desk-alias", json!(["호칭:달연못"])),
        ("hidden", Value::Null),
        ("plain", json!(["minutes"])),
    ] {
        let mut agents = list["agents"].as_array().unwrap().iter();
        let agent = agents.find(|agent| agent["id"] == id).unwrap();
        assert_eq!(agent["peer_keywords"], keywords, "{id}");
    }
    for id in ids {
        let (status, Json(agent)) = agents_crud::get_agent(State(state.clone()), Path(id.into()))
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        let agent = serde_json::json!(agent);
        assert_eq!(agent["agent"]["id"], id);
        assert!(agent["agent"]["prompt_path"].is_null());
        assert!(agent["agent"]["prompt_content"].is_null());
        let body = serde_json::from_value(serde_json::json!({"name": "Updated"})).unwrap();
        let (status, Json(agent)) =
            agents_crud::update_agent(State(state.clone()), Path(id.into()), Json(body))
                .await
                .unwrap();
        assert_eq!(status, StatusCode::OK);
        let agent = serde_json::json!(agent);
        assert_eq!(agent["agent"]["name"], "Updated");
        let (status, _) = agents_crud::delete_agent(State(state.clone()), Path(id.into()))
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM agents WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }
    pool.close().await;
    db.drop().await;
}

const PRIMARY: &str = "decision-api-primary-fixture";
const FALLBACK: &str = "decision-api-fallback-fixture";
const TEST: &str = "server::routes::decision_api::tests::decision_http_contract";
const PROBE: &str = "ADK_TEST_DECISION_HTTP";

fn app() -> Router {
    let mut config = Config::default();
    config.server.auth_token = Some("decision-api-server-fixture".into());
    let state = AppState {
        config: Arc::new(config),
        pg_pool: None,
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: None,
    };
    let access = crate::server::dashboard_auth::DashboardAccess::new(&state.config);
    Router::new().nest("/api", api_router_with_dashboard_access(state, access))
}

async fn call(app: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("authorization", "Bearer decision-api-server-fixture")
        .body(Body::from(body.to_string()))
        .unwrap();
    request.extensions_mut().insert(auth::loopback_peer());
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| panic!("HTTP {status}: invalid JSON response: {error}"));
    (status, body)
}

fn choice(state: Value) -> Value {
    json!({
        "format": "choice", "question": "Which option fits the state?",
        "options": [["a", "First"], ["b", "Second"]], "state": state
    })
}

async fn provider(headers: HeaderMap, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    let question = &body["questions"]["q"];
    let text = body["input"][0]["text"].as_str().unwrap();
    let key = headers["x-goog-api-key"].to_str().unwrap();
    assert_eq!(body["model"], "gemini-decision-2");
    assert!(question["instructions"].as_str().is_some());
    if let Ok(status) = text.parse::<u16>() {
        if key == PRIMARY {
            let error = if status == 400 {
                json!({"error": {"details": [{"reason": "API_KEY_INVALID"}]}})
            } else {
                json!({})
            };
            return (StatusCode::from_u16(status).unwrap(), Json(error));
        }
        assert_eq!(key, FALLBACK);
    } else {
        assert_eq!(key, PRIMARY);
    }
    let answer = match question["type"].as_str().unwrap() {
        "choice" => {
            assert_eq!(question["criteria"], json!({"a":"First", "b":"Second"}));
            json!({"type":"choice", "choice":"a", "probabilities":{"a":0.75, "b":0.25}})
        }
        "score" => {
            assert_eq!(text, "scored");
            assert_eq!(question["criteria"], json!(["low", "high"]));
            json!({"type":"score", "score":0.75, "probabilities":{"0":0.25, "1":0.75}})
        }
        "noul" => {
            assert_eq!(text, r#"{"ready":true}"#);
            assert_eq!(question["criteria"], json!({"true_description":"Ready"}));
            json!({"type":"noul", "noul":0.75})
        }
        other => panic!("unexpected provider format {other}"),
    };
    let mut answer = answer;
    answer["confidence"] = json!(0.9);
    (
        StatusCode::OK,
        Json(json!({"answers":{"q":answer}, "usage":{"totalInputTokens":12}})),
    )
}

async fn formats_fallback_and_usage(app: &Router) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1beta/decisions", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/v1beta/decisions", post(provider)),
        )
        .await
        .unwrap();
    });
    let gate = DecisionGate::for_test(
        DecisionGateConfig::default(),
        [Some(PRIMARY), Some(FALLBACK)],
        endpoint,
    );
    assert!(gate.install_for_test());

    for (body, answer, probabilities) in [
        (
            choice(json!("selected")),
            json!("a"),
            json!({"a":0.75, "b":0.25}),
        ),
        (
            json!({"format":"score", "question":"How high?", "state":"scored", "levels":["low","high"]}),
            json!(0.75),
            json!({"0":0.25, "1":0.75}),
        ),
        (
            json!({"format":"bool", "question":"Ready?", "state":{"ready":true}, "true_description":"Ready"}),
            json!(true),
            json!({"false":0.25, "true":0.75}),
        ),
    ] {
        assert_eq!(
            call(app, "POST", "/api/decision", body).await,
            (
                StatusCode::OK,
                json!({"answer":answer, "confidence":0.9, "probabilities":probabilities})
            )
        );
    }
    for status in [429, 402, 403, 401, 400] {
        let (actual, body) = call(app, "POST", "/api/decision", choice(json!(status))).await;
        assert_eq!(actual, StatusCode::OK, "provider status {status}: {body}");
        assert_eq!(body["answer"], "a");
    }
    assert_eq!(
        call(app, "POST", "/api/decision", choice(json!(500))).await,
        (
            StatusCode::BAD_GATEWAY,
            json!({"error":"decision_no_answer", "reason":"provider_error"})
        )
    );
    assert_eq!(
        call(app, "POST", "/api/decision", choice(json!(" "))).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error":"decision_no_answer", "reason":"invalid_request"})
        )
    );
    let mut unknown_format = choice(json!("selected"));
    unknown_format["format"] = json!("unsupported");
    assert_eq!(
        call(app, "POST", "/api/decision", unknown_format).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error":"decision_no_answer", "reason":"invalid_request"})
        )
    );
    let (_, metrics) = call(app, "GET", "/api/health/detail", Value::Null).await;
    assert_eq!(
        metrics["decision_gate"],
        json!({"calls":9, "input_tokens":96})
    );
    upstream.abort();
}

async fn missing_key_is_disabled(app: &Router) {
    let gate = DecisionGate::for_test(
        DecisionGateConfig::default(),
        [None, None],
        "http://127.0.0.1:1".into(),
    );
    assert!(gate.install_for_test());
    assert_eq!(
        call(app, "POST", "/api/decision", choice(json!("selected"))).await,
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"decision_disabled", "reason":"missing_key"})
        )
    );
    let (_, metrics) = call(app, "GET", "/api/health/detail", Value::Null).await;
    assert_eq!(
        metrics["decision_gate"],
        json!({"calls":0, "input_tokens":0})
    );
}

pub(super) fn run_decision_http_contract() {
    if let Ok(mode) = std::env::var(PROBE) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let app = app();
                match mode.as_str() {
                    "configured" => formats_fallback_and_usage(&app).await,
                    "missing_key" => missing_key_is_disabled(&app).await,
                    _ => unreachable!(),
                }
            });
        return;
    }
    for mode in ["configured", "missing_key"] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env(PROBE, mode)
            .args([TEST, "--exact", "--nocapture"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{mode}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(unix)]
pub(super) mod desktop_handoff {
    use super::super::desktop_handoff::tests::fixture::Fake;
    use super::*;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::domain::bot_role::UtilityBotRole;
    use crate::services::chat::status::{HealthRegistry, register_inject_runtime};
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;

    use crate::test_support::wait::{WAIT_CAP, await_within};
    use axum::extract::ConnectInfo;
    use axum::http::header;
    use futures::StreamExt;
    use std::os::unix::fs::PermissionsExt;
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

    const LOCAL: &str = "127.0.0.1:50000";
    const TAILNET: &str = "100.64.0.12:50000";
    const OTHER_DEVICE: &str = "100.64.0.13:50000";
    const BEARER: &str = "Bearer desktop-handoff-fixture";
    const SERVING: &str = "http://100.64.0.11:8791";
    const FAKE_DRIVER: &str = r#"#!/usr/bin/env python3
import json, socket, struct, sys, zlib
from pathlib import Path
tool, args = sys.argv[2], json.load(sys.stdin)
with Path(__file__).with_name("driver.log").open("a") as log:
    log.write(json.dumps([tool, args]) + "\n")
if tool == "set_window_frame" and args["window_id"] == 94:
    if not Path(__file__).with_name("virtual").exists():
        Path(__file__).with_name("neighbor").write_text(str(args["height"]))
    print(json.dumps({"ok":True,"effect":"unverifiable"}))
    sys.exit()
if tool == "set_window_frame":
    Path(__file__).with_name("frame").write_text(json.dumps({k:v for k,v in args.items() if k != "session"}))
    print(json.dumps({"ok":True,"effect":"confirmed"}))
    sys.exit()
context = Path(__file__).with_name(args["session"])
ended = context.with_suffix(".ended")
if ended.exists():
    print(json.dumps({"structuredContent":{"code":"session_ended","effect":"refused"}}))
    sys.exit()
marker = Path(__file__).with_name(tool + ".fail")
if marker.exists():
    marker.unlink()
    sys.exit(1)
marker = Path(__file__).with_name(tool + ".sock")
if marker.exists():
    with socket.socket(socket.AF_UNIX) as gate:
        gate.settimeout(1)
        gate.connect(str(marker))
        marker.unlink()
        assert gate.recv(1) == b"+"
marker = Path(__file__).with_name(tool + (".foreground" if args.get("delivery_mode") == "foreground" else ".refuse"))
if marker.exists():
    marker_code = marker.read_text() or "background_unavailable"
    marker.unlink()
    print(json.dumps({"code": marker_code, "effect": "refused"}))
    sys.exit(1)
if tool == "bring_to_front":
    lost = all(Path(__file__).with_name(name).exists() for name in ("front-lost", "virtual"))
    activated = args["pid"] == 41 and args["window_id"] == 93 and not lost
    if activated:
        Path(__file__).with_name("foreground").write_text(str(args["window_id"]))
    print(json.dumps({"activated": activated}))
    sys.exit()
if tool == "list_windows":
    override = context.with_name("windows.json")
    if override.exists():
        print(override.read_text())
        sys.exit()
    frame = context.with_name("frame")
    bounds = json.loads(frame.read_text()) if frame.exists() else {"x":1300,"y":10,"width":500,"height":300}
    windows = [{"pid":41,"window_id":93,"title":"Workspace","bounds":bounds,"is_on_screen":not context.with_name("offscreen").exists()}]
    print(json.dumps({"windows":[] if context.with_name("closed").exists() else windows}))
    sys.exit()
space = context.with_name("space")
if tool == "get_window_state" and args.get("screenshot_out_file"):
    left, top, width, height = {"other":(0,0,0,0), "list":(60,20,20,17), "open":(20,20,70,50)}.get(space.read_text(), (0,0,0,0))
    plate = lambda x, y: left <= x < left + width and top <= y < top + height
    rows = b"".join(b"\0" + b"".join(b"\xea\x33\xc3" if plate(x, y) else b"\xff\xff\xff" for x in range(100)) for y in range(100))
    chunk = lambda kind, body: struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
    Path(args["screenshot_out_file"]).write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 100, 100, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
    name = lambda text: {"role":"AXStaticText","value":text,"frame":{"x":1310,"y":30,"w":20,"h":2}}
    names = {"other":[name("Trip"), name("Other")], "names":[name("Trip"), {"role":"?","label":"Trip","frame":{"x":1300,"y":10,"w":50,"h":50}}]}.get(space.read_text(), [])
    print(json.dumps({"window_bounds":{"x":1300,"y":10,"width":50,"height":50}, "screenshot_width":100, "screenshot_height":100, "observations":names,
        "elements":[{"role":"AXButton","label":"Open Space list","screenshot_frame":{"x":0,"y":0,"w":10,"h":10}}]}))
    sys.exit()
if tool == "click" and space.exists():
    state, x, y = space.read_text(), args["x"], args["y"]
    if (x, y) == (5, 5):
        space.write_text({"other":"list", "alone":"names"}.get(state, "other"))
    elif state in ("other", "names") and (x, y) == (40, 42):
        space.write_text("open" if state == "names" else "wrong")
    elif state == "list" and abs(x - 70) < 1 and abs(y - 28) < 1:
        space.write_text("open")
    print(json.dumps({"effect":"unverifiable"}))
    sys.exit()
if tool == "get_window_state":
    if args.get("include_accessibility_tree") and args.get("tree_format") == "elements":
        page = json.loads(context.with_name("page").read_text())
        rows = [{"role":"TabItem","title":"결제 승인"},
                {"role":"AXRadioButton","subrole":"AXTabButton","label":"결제 승인","selected":False}]
        rows.extend(page.pop("elements", []))
        if args.get("query"):
            terms = args["query"].casefold().split("|")
            rows = [r for r in rows if any(t in (r.get("label") or r.get("title", "")).casefold() for t in terms)]
        if len(rows) > 2000:
            page["truncated"] = True
        print(json.dumps({"structuredContent": {
            "pid":args["pid"],"window_id":args["window_id"],"window_title":"Workspace",
            "elements":rows[:2000], **page}}))
        sys.exit()
    assert args["max_image_dimension"] == 0 and args["include_accessibility_tree"] is False
    Path(sys.argv[sys.argv.index("--screenshot-out-file") + 1]).write_bytes(b"discard")
    context.touch()
if tool in ("click", "drag") and not context.exists():
    print(json.dumps({"code":"screenshot_context_missing", "reason":"window_never_read"}))
    sys.exit(1)
if tool == "end_session":
    context.unlink(missing_ok=True)
    ended.touch()
print(json.dumps({"ok": True, "effect": "unverifiable" if tool in ("click", "drag") else "confirmed"}))
"#;

    async fn card_bot(registry: &HealthRegistry) -> MockDiscord {
        let latest = Arc::new(std::sync::Mutex::new(None::<Value>));
        let mock = MockDiscord::start_with_request(move |method, _, body| {
            let mut card = latest.lock().unwrap();
            if method.as_str() == "PATCH"
                && let Some(start) = body.iter().position(|b| *b == b'{')
                && let Some(Ok(doc)) = serde_json::Deserializer::from_slice(&body[start..])
                    .into_iter::<Value>()
                    .next()
                && doc["components"][0]["components"][1]["custom_id"].is_string()
            {
                *card = Some(doc);
            }
            std::future::ready(if method.as_str() == "GET" {
                card.clone().map(|doc| (200, doc))
            } else {
                None
            })
        })
        .await;
        crate::services::chat::outbound::bot_http::clients(registry)
            .set_utility_bot_http_for_tests(UtilityBotRole::Notify, mock.http.clone())
            .await;
        mock
    }

    async fn wait_for_closed_card(bot: &MockDiscord, reason: &str) {
        crate::test_support::wait::poll_within(
            async || {
                let writes = bot.every_write();
                let Some(request) = writes.last().filter(|w| w.contains(reason)) else {
                    return Err("card still open".into());
                };
                assert!(request.starts_with("PATCH ") && request.contains("/messages/900001 "));
                let closed: Value =
                    serde_json::from_str(request.splitn(3, ' ').nth(2).unwrap()).unwrap();
                assert_eq!(closed["attachments"], json!([]));
                assert_eq!(closed["components"], json!([]));
                assert_eq!(closed["content"], "");
                assert!(closed["embeds"][0]["thumbnail"].is_null());
                assert!(!closed.to_string().contains("/handoff/"));
                Ok(())
            },
            WAIT_CAP,
            "remove card link and attachment",
        )
        .await
        .unwrap();
    }

    async fn driver_call(listener: &tokio::net::UnixListener) -> tokio::net::UnixStream {
        await_within(listener.accept(), std::time::Duration::from_secs(1))
            .await
            .unwrap()
            .0
    }

    fn handoff_app(
        root: &std::path::Path,
        pool: Option<sqlx::PgPool>,
        registry: Option<Arc<HealthRegistry>>,
        link_base: &str,
        capture: Fake,
    ) -> Router {
        let mut state = state(root);
        let mut config = (*state.config).clone();
        config.server.auth_token = Some("desktop-handoff-fixture".into());
        config.discord.owner_id = Some(200);
        state.config = Arc::new(config);
        state.pg_pool = pool;
        state.health_registry = registry;
        with_driver(root, state, link_base, capture)
    }

    fn with_driver(
        root: &std::path::Path,
        mut state: AppState,
        link_base: &str,
        capture: Fake,
    ) -> Router {
        let config = Arc::make_mut(&mut state.config);
        config.server.host = "0.0.0.0".into();
        config.server.allow_insecure_nonloopback_bind = true;
        config.cluster.api_base_url = Some(link_base.into());
        let driver = root.join("fake-cua");
        std::fs::write(&driver, FAKE_DRIVER).unwrap();
        std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();
        Router::new().nest(
            "/api",
            capture
                .router(state.clone(), driver)
                .merge(crate::server::routes::protected_api_domain(
                    Router::new()
                        .route(
                            "/routines/{id}/runs",
                            axum::routing::get(crate::server::routes::routines::list_routine_runs),
                        )
                        .route(
                            "/channels/{id}/clear",
                            axum::routing::post(
                                crate::server::routes::channel_clear_api::clear_channel,
                            ),
                        ),
                    state.clone(),
                ))
                .with_state(state),
        )
    }

    async fn send(
        app: &Router,
        method: &str,
        path: &str,
        peer: &str,
        headers: &[(&str, &str)],
        body: Value,
    ) -> axum::response::Response {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        for (key, value) in headers {
            builder = builder.header(*key, *value);
        }
        let mut request = builder.body(Body::from(body.to_string())).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(peer.parse::<std::net::SocketAddr>().unwrap()));
        await_within(app.clone().oneshot(request), WAIT_CAP)
            .await
            .unwrap()
    }

    async fn json_body(response: axum::response::Response) -> Value {
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn desktop_handoff_rejects_untrusted_peers_and_browser_creators() {
        let root = tempfile::tempdir().unwrap();
        let app = handoff_app(root.path(), None, None, SERVING, Fake::default());
        let loopback_only = handoff_app(
            root.path(),
            None,
            None,
            "http://127.0.0.1:8791",
            Fake::default(),
        );
        let refused = send(
            &loopback_only,
            "POST",
            "/api/handoffs",
            LOCAL,
            &[("authorization", BEARER)],
            json!({}),
        )
        .await;
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            json_body(refused).await["error"],
            "handoff_node_not_serving"
        );
        let frame = "/api/handoff/AAAAAAAAAAAAAAAAAAAAAA/screen";
        for (method, path, peer, headers, expected) in [
            (
                "GET",
                frame,
                "192.168.0.5:50000",
                vec![],
                StatusCode::FORBIDDEN,
            ),
            (
                "GET",
                frame,
                LOCAL,
                vec![("forwarded", "for=100.71.169.11")],
                StatusCode::FORBIDDEN,
            ),
            (
                "GET",
                frame,
                TAILNET,
                vec![("x-forwarded-for", "192.168.0.5")],
                StatusCode::FORBIDDEN,
            ),
            ("GET", frame, TAILNET, vec![], StatusCode::GONE),
            ("GET", frame, LOCAL, vec![], StatusCode::FORBIDDEN),
            (
                "POST",
                "/api/handoff/AAAAAAAAAAAAAAAAAAAAAA/input",
                LOCAL,
                vec![],
                StatusCode::FORBIDDEN,
            ),
            (
                "POST",
                "/api/handoff/AAAAAAAAAAAAAAAAAAAAAA/done",
                LOCAL,
                vec![],
                StatusCode::FORBIDDEN,
            ),
            (
                "POST",
                "/api/handoffs",
                LOCAL,
                vec![],
                StatusCode::UNAUTHORIZED,
            ),
            (
                "POST",
                "/api/handoffs",
                TAILNET,
                vec![("authorization", BEARER)],
                StatusCode::FORBIDDEN,
            ),
            (
                "POST",
                "/api/handoffs",
                LOCAL,
                vec![
                    ("authorization", BEARER),
                    ("origin", "http://localhost:8791"),
                ],
                StatusCode::FORBIDDEN,
            ),
        ] {
            let response = send(&app, method, path, peer, &headers, json!({})).await;
            assert_eq!(
                response.status(),
                expected,
                "{method} {path} {peer} {headers:?}"
            );
        }
    }

    #[tokio::test]
    async fn desktop_handoff_refuses_restart_and_held_deploy_before_capture() {
        let root = tempfile::tempdir().unwrap();
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let runtime = register_inject_runtime(&registry, &[], None).await;
        let app = handoff_app(root.path(), None, Some(registry), SERVING, Fake::default());
        let auth = [("authorization", BEARER)];
        let request = || send(&app, "POST", "/api/handoffs", LOCAL, &auth, json!({}));
        let refused = |response: axum::response::Response| async move {
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let body = json_body(response).await;
            assert_eq!(body["error"], "handoff_restart_pending");
            assert!(body["message"].as_str().unwrap().contains("다시 요청"));
            assert!(body.get("url").is_none());
        };
        let pending = root.path().join("restart_pending");
        std::fs::write(&pending, b"nonce=fixture\n").unwrap();
        refused(request().await).await;
        std::fs::write(
            root.path().join("restart_cancelled.fixture"),
            b"nonce=fixture\n",
        )
        .unwrap();
        assert_eq!(request().await.status(), StatusCode::BAD_REQUEST);
        std::fs::remove_file(&pending).unwrap();

        use std::sync::atomic::Ordering;
        runtime
            .restart
            .restart_pending
            .store(true, Ordering::Release);
        refused(request().await).await;
        runtime
            .restart
            .restart_pending
            .store(false, Ordering::Release);
        runtime.restart.shutting_down.store(true, Ordering::Release);
        refused(request().await).await;
        runtime
            .restart
            .shutting_down
            .store(false, Ordering::Release);

        let runtime_dir = root.path().join("runtime");
        std::fs::create_dir(&runtime_dir).unwrap();
        let file = std::fs::File::create(runtime_dir.join("deploy-release.lock")).unwrap();
        file.try_lock().unwrap();
        refused(request().await).await;
        drop(file);
        assert_eq!(request().await.status(), StatusCode::BAD_REQUEST);
        let lock_dir = runtime_dir.join("deploy-release.lock.d");
        std::fs::create_dir(&lock_dir).unwrap();
        refused(request().await).await;
        std::fs::remove_dir(lock_dir).unwrap();
        assert_eq!(request().await.status(), StatusCode::BAD_REQUEST);
        assert!(!root.path().join("driver.log").exists());
        assert_eq!(
            json_body(
                send(
                    &app,
                    "GET",
                    "/api/handoffs",
                    LOCAL,
                    &[("authorization", BEARER)],
                    Value::Null
                )
                .await
            )
            .await["active"],
            0
        );
    }

    async fn pg_app(
        root: &std::path::Path,
        capture: Fake,
    ) -> (
        Router,
        sqlx::PgPool,
        TestPostgresDb,
        Fake,
        (Arc<crate::services::chat::SharedData>, MockDiscord),
    ) {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            "handoff-agent",
            Some("7896451"),
            None,
        )
        .await;
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let runtime = register_inject_runtime(&registry, &[7_896_451], Some(pool.clone())).await;
        let bot = card_bot(&registry).await;
        let _listener = crate::services::chat::pg_wakeup::listening_for_tests(&pool).await;
        let app = handoff_app(
            root,
            Some(pool.clone()),
            Some(registry),
            SERVING,
            capture.clone(),
        );
        (app, pool, db, capture, (runtime, bot))
    }

    async fn handoff_from_tab(text: &str, page: Value) -> (StatusCode, Value, Vec<String>) {
        let root = tempfile::tempdir().unwrap();
        let (app, pool, db, _, (_runtime, bot)) = pg_app(root.path(), Fake::windows()).await;
        let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
        std::fs::write(root.path().join("page"), page.to_string()).unwrap();
        let mut body = card_request(true);
        body["expect_text"] = json!(text);
        let response = post_card(&app, body).await;
        let result = (
            response.status(),
            json_body(response).await,
            bot.every_write(),
        );
        drop(app);
        pool.close().await;
        db.drop().await;
        result
    }

    #[tokio::test]
    async fn other_tab_posts_no_card_pg() {
        let page = json!({"observations":[{"role":"AXStaticText","value":"개인 메일"}]});
        let (status, reply, writes) = handoff_from_tab("결제 승인", page).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(reply["message"].as_str().unwrap().contains("Workspace"));
        assert!(reply["message"].as_str().unwrap().contains("찾지 못했어요"));
        assert!(!reply.to_string().contains("개인 메일"));
        assert!(writes.is_empty());
    }

    #[tokio::test]
    async fn incomplete_page_requests_retry_without_posting_pg() {
        for page in [
            json!({"code":"unavailable", "window_title":"Unverified"}),
            json!({"web_content_pending":"Loading", "observations":[{"value":"결제 승인"}]}),
            json!({"truncated":true}),
        ] {
            let (status, reply, writes) = handoff_from_tab("결제 승인", page).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            let message = reply["message"].as_str().unwrap();
            assert!(message.contains("다시 요청") && message.contains("Workspace"));
            assert!(writes.is_empty());
        }
    }

    #[tokio::test]
    async fn large_page_requires_literal_text_pg() {
        let mut rows = vec![json!({"role":"AXButton","label":"다음"}); 2000];
        rows.push(json!({"role":"AXRadioButton","label":"Pay|Later"}));
        let page = json!({"elements":rows});
        let (status, _, writes) = handoff_from_tab("PAY|Later", page.clone()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(writes.is_empty());
        let (status, _, writes) = handoff_from_tab("Pay|Later", page).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(writes.iter().filter(|w| w.starts_with("POST ")).count(), 1);
    }

    #[tokio::test]
    async fn matching_tab_posts_one_card_pg() {
        let page = json!({"observations":[{"role":"AXStaticText","value":"결제 승인 요청"}]});
        let (status, _, writes) = handoff_from_tab("결제 승인", page).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(writes.iter().filter(|w| w.starts_with("POST ")).count(), 1);
        assert_eq!(writes.iter().filter(|w| w.contains("화면 열기")).count(), 1);
        assert!(!writes.iter().any(|w| w.contains("결제 승인")));
    }

    fn fake_ego(root: &std::path::Path) {
        let ego = root.join("ego-browser");
        let reply = r#"{"id":7,"fault":null,"others":["Other"]}"#;
        std::fs::write(&ego, format!("#!/bin/sh\necho 'adk:{reply}'\n")).unwrap();
        std::fs::set_permissions(ego, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn lone_task_space_without_a_thumbnail_opens_pg() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let (app, pool, db, _, (_runtime, bot)) = pg_app(dir, Fake::windows()).await;
        let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
        fake_ego(dir);
        std::fs::write(dir.join("space"), "alone").unwrap();
        let mut body = card_request(false);
        body["space"] = json!({"name":"Trip","tab":"p1"});
        let card = json_body(post_card(&app, body).await).await;
        let (status, opened) = open_card(&app, card["close_id"].as_str().unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{opened}");
        assert_eq!(std::fs::read_to_string(dir.join("space")).unwrap(), "open");
        drop(app);
        pool.close().await;
        db.drop().await;
    }

    fn remote_tool(root: &std::path::Path) {
        let tool = root.join("tailremote");
        std::fs::write(
            &tool,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$1 $2" in
"status ") test -f busy && echo 'Sessions: 1' || echo 'Sessions: none';;
"display add") echo add >> added; touch virtual; test ! -f fail-add;;
"display remove")
    test ! -f fail-remove || exit 1
    rm virtual;;
*) exit 1;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(tool, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn remote_card_keeps_deploy_drain_active_across_restart_and_preserves_ego_space_pg() {
        async fn active(app: &Router) -> u64 {
            json_body(
                send(
                    app,
                    "GET",
                    "/api/handoffs",
                    LOCAL,
                    &[("authorization", BEARER)],
                    Value::Null,
                )
                .await,
            )
            .await["active"]
                .as_u64()
                .unwrap()
        }

        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let _listener = crate::services::chat::pg_wakeup::listening_for_tests(&pool).await;
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            "handoff-agent",
            Some("7896451"),
            None,
        )
        .await;
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let runtime = register_inject_runtime(&registry, &[7_896_451], Some(pool.clone())).await;
        let bot = card_bot(&registry).await;
        let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
        remote_tool(dir);
        let ego = dir.join("ego-browser");
        let reply = r#"{"id":7,"fault":null,"others":["Other"]}"#;
        std::fs::write(
            &ego,
            format!("#!/bin/sh\necho call >> \"$(dirname \"$0\")/ego.log\"\necho 'adk:{reply}'\n"),
        )
        .unwrap();
        std::fs::set_permissions(ego, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(dir.join("space"), "alone").unwrap();
        let serve = || {
            handoff_app(
                dir,
                Some(pool.clone()),
                Some(registry.clone()),
                SERVING,
                Fake::mac(dir),
            )
        };
        let app = serve();
        assert_eq!(active(&app).await, 0);

        let mut body = card_request(false);
        body["space"] = json!({"name": "Trip", "tab": "p1"});
        let created = post_card(&app, body).await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let id = json_body(created).await["close_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let lock = std::fs::File::create(dir.join("runtime/deploy-release.lock")).unwrap();
        lock.try_lock().unwrap();
        assert_eq!(active(&app).await, 1);
        let blocked = post_card(&app, card_request(false)).await;
        assert_eq!(blocked.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(json_body(blocked).await["error"], "handoff_restart_pending");
        let (status, opened) = open_card(&app, &id).await;
        drop(lock);
        assert_eq!(status, StatusCode::OK, "{opened}");
        assert_eq!(std::fs::read_to_string(dir.join("space")).unwrap(), "open");

        let pending = dir.join("restart_pending");
        std::fs::write(&pending, b"nonce=fixture\n").unwrap();
        let (status, refused) = open_card(&app, &id).await;
        std::fs::remove_file(&pending).unwrap();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{refused}");
        assert_eq!(refused["error"], "handoff_restart_pending");

        runtime
            .restart
            .restart_pending
            .store(true, std::sync::atomic::Ordering::Release);
        let (status, refused) = open_card(&app, &id).await;
        runtime
            .restart
            .restart_pending
            .store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{refused}");
        assert_eq!(refused["error"], "handoff_restart_pending");

        drop(app);
        let app = serve();
        assert_eq!(active(&app).await, 1);

        let listener = tokio::net::UnixListener::bind(dir.join("bring_to_front.sock")).unwrap();
        let while_opening = async {
            use tokio::io::AsyncWriteExt;
            let mut gate = await_within(listener.accept(), WAIT_CAP).await.unwrap().0;
            assert!(active(&app).await >= 1);
            gate.write_all(b"+").await.unwrap();
        };
        let ((status, reopened), ()) = tokio::join!(open_card(&app, &id), while_opening);
        assert_eq!(status, StatusCode::OK, "{reopened}");
        let stranger = send(
            &app,
            "POST",
            &format!("/api/handoff/{id}/screen"),
            OTHER_DEVICE,
            &[],
            Value::Null,
        )
        .await;
        assert_eq!(stranger.status(), StatusCode::GONE);
        assert_eq!(json_body(stranger).await["error"], "handoff_other_device");

        let ego_calls = std::fs::read_to_string(dir.join("ego.log"))
            .unwrap()
            .lines()
            .count();
        std::fs::write(dir.join("busy"), []).unwrap();
        std::fs::write(dir.join("fail-remove"), []).unwrap();
        let closed = send(
            &app,
            "POST",
            "/api/handoffs/close",
            LOCAL,
            &[("authorization", BEARER)],
            json!({"agent_id": "handoff-agent", "id": id}),
        )
        .await;
        assert_eq!(closed.status(), StatusCode::OK);
        wait_for_closed_card(&bot, "끝났").await;
        assert_eq!(
            std::fs::read_to_string(dir.join("ego.log"))
                .unwrap()
                .lines()
                .count(),
            ego_calls
        );
        assert_eq!(std::fs::read_to_string(dir.join("space")).unwrap(), "open");
        assert!(active(&app).await >= 1);
        std::fs::remove_file(dir.join("busy")).unwrap();
        assert_eq!(active(&app).await, 0);
        std::fs::remove_file(dir.join("fail-remove")).unwrap();

        drop(app);
        drop(_listener);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn mac_handoff_shares_primary_and_retries_pg() {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let _listener = crate::services::chat::pg_wakeup::listening_for_tests(&pool).await;
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            "handoff-agent",
            Some("7896451"),
            None,
        )
        .await;
        for case in [
            "empty",
            "fail-add",
            "hidden",
            "other",
            "front-lost",
            "virtual",
        ] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
            let _runtime =
                register_inject_runtime(&registry, &[7_896_451], Some(pool.clone())).await;
            let bot = card_bot(&registry).await;
            let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
            let app = handoff_app(
                dir,
                Some(pool.clone()),
                Some(registry),
                SERVING,
                Fake::mac(dir),
            );
            remote_tool(dir);
            std::fs::write(dir.join(case), []).unwrap();
            let created = create_link(&app).await;
            assert_eq!(created.status(), StatusCode::CREATED, "{case}");
            let reply = json_body(created).await;
            assert!(bot.every_write().iter().any(|w| w.contains("/handoff/")));
            if case == "empty" {
                assert!(reply["url"].as_str().unwrap().contains("/handoff/"));
                continue;
            }
            assert!(!dir.join("added").exists());
            let id = reply["close_id"].as_str().unwrap();
            let shared = json!({"url":"https://node-a.tail1234.ts.net:7443/display/00000000-0000-4000-8000-000000000002","shared":true});
            let logs = tempfile::NamedTempFile::new_in(dir).unwrap();
            crate::logging::test_capture::pin_callsite_interest();
            let _capture = tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_ansi(false)
                    .without_time()
                    .with_max_level(tracing::Level::WARN)
                    .with_writer(Arc::new(logs.reopen().unwrap()))
                    .finish(),
            );
            if case == "other" {
                std::fs::write(dir.join("fail-remove"), []).unwrap();
                let (status, opened) = open_card(&app, id).await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(opened, shared);
                std::fs::remove_file(dir.join("fail-remove")).unwrap();
            }
            let (status, opened) = open_card(&app, id).await;
            assert_eq!(dir.join("virtual").exists(), case == "virtual");
            if case == "front-lost" {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                assert!(opened["url"].is_null());
                continue;
            }
            assert_eq!(status, StatusCode::OK, "{case}");
            assert_eq!(opened, shared);
            assert_eq!(
                std::fs::read_to_string(dir.join("foreground")).unwrap(),
                "93"
            );
            if case == "fail-add" {
                let warnings = std::fs::read_to_string(logs.path()).unwrap();
                let mut lines = warnings
                    .lines()
                    .filter(|line| line.contains("display add failed"));
                let reason = lines.next().unwrap();
                assert!(!reason.contains(id) && !reason.contains("ts.net"));
                assert!(lines.next().is_none());
                let frame = || -> Value {
                    serde_json::from_slice(&std::fs::read(dir.join("frame")).unwrap()).unwrap()
                };
                assert_eq!(
                    frame(),
                    json!({"pid":41,"window_id":93,"x":0,"y":0,"width":1200,"height":800})
                );
                let body = json!({"agent_id":"handoff-agent","id":id});
                let closed = send(
                    &app,
                    "POST",
                    "/api/handoffs/close",
                    LOCAL,
                    &[("authorization", BEARER)],
                    body,
                )
                .await;
                assert_eq!(closed.status(), StatusCode::OK);
                wait_for_closed_card(&bot, "끝났").await;
                assert_eq!(
                    frame(),
                    json!({"pid":41,"window_id":93,"x":4,"y":8,"width":500,"height":300})
                );
            }
            if case == "other" {
                std::fs::remove_file(dir.join(case)).unwrap();
                std::fs::write(dir.join("display-id"), "screen_A:2").unwrap();
                let (status, opened) = open_card(&app, id).await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(
                    opened,
                    json!({"url":"https://node-a.tail1234.ts.net:7443/display/screen_A%3A2","shared":false})
                );
            }
        }
        drop(_listener);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn tailremote_card_and_completion_once_across_restart_pg() {
        use crate::services::chat::discord_fixture::make_shared_data_for_tests;
        use crate::services::chat::{
            Data,
            button_cards::fixtures::{click, press_button},
            outbound::registry::new_registry,
            pg_wakeup::listening_for_tests,
            status::{hold_busy_channel, queue_texts},
            test_fixtures::rest_for_test,
        };
        for case in ["local", "restart", "remote", "late", "mac"] {
            let root = crate::config::TestRuntimeRootGuard::new();
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let channel = 7_896_451;
            crate::db::agents::insert_agent_channels_for_tests(
                &pool,
                "handoff-agent",
                Some("7896451"),
                None,
            )
            .await;
            remote_tool(root.path());
            let _listener = listening_for_tests(&pool).await;
            let registry = Arc::new(new_registry());
            let sent = Arc::new(std::sync::OnceLock::<Value>::new());
            let saved = sent.clone();
            let bot = MockDiscord::start_with_request(move |method, _, body| {
                if method.as_str() == "PATCH" && saved.get().is_none() {
                    let start = body.iter().position(|b| *b == b'{').unwrap();
                    let mut docs = serde_json::Deserializer::from_slice(&body[start..]).into_iter();
                    saved.set(docs.next().unwrap().unwrap()).unwrap();
                }
                std::future::ready(
                    (method.as_str() == "GET").then(|| (200, saved.get().unwrap().clone())),
                )
            })
            .await;
            let _rest = rest_for_test(bot.http.clone());
            let runtime = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
            assert!(queue_texts(&runtime, channel).await.is_empty(), "{case}");
            let busy = hold_busy_channel(&runtime, channel).await;
            let serve = |path: &std::path::Path, owner: &Arc<HealthRegistry>| {
                let capture = if case == "mac" && path == root.path() {
                    Fake::mac(path)
                } else {
                    Fake::windows()
                };
                handoff_app(
                    path,
                    Some(pool.clone()),
                    Some(owner.clone()),
                    SERVING,
                    capture,
                )
            };
            let remote = matches!(case, "remote" | "late" | "mac");
            let creator = if remote {
                let owner = Arc::new(new_registry());
                let shared = make_shared_data_for_tests();
                shared.settings.write().await.allowed_channel_ids = vec![channel];
                owner.register_worker("claude".into(), shared).await;
                owner
            } else {
                registry.clone()
            };
            if case == "local" {
                for (case, why) in [
                    ("no name", "설치"),
                    ("missing", "설치"),
                    ("off", "Ready"),
                    ("url", "HTTPS"),
                ] {
                    let mut capture = Fake::windows();
                    match case {
                        "no name" => capture.name = None,
                        "missing" => capture.status_code = None,
                        "off" => capture.status_code = Some(StatusCode::SERVICE_UNAVAILABLE),
                        _ => capture.name = Some("node-a.example.org"),
                    }
                    let app = handoff_app(
                        root.path(),
                        Some(pool.clone()),
                        Some(creator.clone()),
                        SERVING,
                        capture,
                    );
                    let response = create_link(&app).await;
                    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{case}");
                    let error = json_body(response).await;
                    assert!(error["message"].as_str().unwrap().contains(why), "{case}");
                    assert!(bot.every_write().is_empty(), "{case}");
                }
            }
            if case == "mac" {
                std::fs::write(root.path().join("neighbor"), "977").unwrap();
            }
            let app = serve(root.path(), &creator);
            if case == "local" {
                let mut empty = card_request(false);
                empty["expect_text"] = json!("   ");
                assert_eq!(
                    post_card(&app, empty).await.status(),
                    StatusCode::BAD_REQUEST
                );
                assert!(bot.every_write().is_empty());
            }
            let display = match case {
                "mac" => "virtual",
                _ => "DISPLAY1",
            };
            let hidden = case == "late";
            let created = create_card(&app, hidden).await;
            assert_eq!(created.status(), StatusCode::CREATED);
            let result = json_body(created).await;
            assert!(result["expires_at"].is_null() && result["close_id"].is_string());
            let writes = bot.requests_for(channel);
            let edit = writes.iter().find(|w| w.contains("화면 열기")).unwrap();
            assert!(!edit.contains("까지"));
            let card = sent.get().unwrap();
            assert_eq!(card["content"], "");
            let hint = "처음 여는 화면이면 위쪽 마우스 모양을 한 번 눌러 꺼 주세요. 그러면 누른 자리가 눌려요.";
            assert_eq!(
                card["embeds"][0]["description"],
                format!("{hint}\n이유 · 본인 인증이 필요해요."),
                "{case}"
            );
            assert!(!card["embeds"].to_string().contains("node-a"));
            assert!(card["embeds"][0]["thumbnail"].is_null() && !edit.contains("window.jpg"));
            let buttons = &card["components"][0]["components"];
            let id = result["close_id"].as_str().unwrap();
            assert_eq!(
                buttons[0]["url"],
                format!("http://node-a.tail1234.ts.net:8791/handoff/{id}")
            );
            let screen = format!("/api/handoff/{id}/screen");
            let preview = send(&app, "GET", &screen, TAILNET, &[], Value::Null).await;
            assert_eq!(preview.status(), StatusCode::GONE);
            assert!(!root.path().join("foreground").exists());
            assert!(!root.path().join("added").exists());
            for peer in [TAILNET, OTHER_DEVICE, TAILNET] {
                let response = send(&app, "POST", &screen, peer, &[], Value::Null).await;
                if peer == OTHER_DEVICE {
                    assert_eq!(response.status(), StatusCode::GONE, "{case}");
                    let refused = json_body(response).await;
                    assert_eq!(refused["error"], "handoff_other_device", "{case}");
                    assert!(refused["url"].is_null(), "{case}");
                    continue;
                }
                assert_eq!(response.status(), StatusCode::OK, "{case}");
                let opened = json_body(response).await;
                let url = format!("https://node-a.tail1234.ts.net:7443/display/{display}");
                assert_eq!(opened, json!({"url":url,"shared":case != "mac"}));
            }
            assert_eq!(root.path().join("virtual").exists(), case == "mac");
            assert_eq!(
                std::fs::read_to_string(root.path().join("foreground")).unwrap(),
                "93"
            );
            assert_eq!(buttons[1]["label"], "다 했어요");
            let custom = buttons[1]["custom_id"].as_str().unwrap();
            let other = tempfile::tempdir().unwrap();
            let gateway = remote.then(|| serve(other.path(), &registry));
            let app = match case {
                "restart" => {
                    drop(app);
                    let restarted = serve(root.path(), &creator);
                    assert_eq!(open_card(&restarted, id).await.0, StatusCode::OK);
                    Some(restarted)
                }
                "late" => {
                    drop(app);
                    None
                }
                _ => Some(app),
            };
            let mut shared = make_shared_data_for_tests();
            Arc::get_mut(&mut shared).unwrap().health_registry = Arc::downgrade(&registry);
            shared.settings.write().await.owner_user_id = Some(200);
            let data = Data {
                shared,
                token: String::new(),
                provider: crate::domain::provider::ProviderKind::Claude,
            };
            let press = async |user: u64, message: u64| {
                let mut i = click("", 0, 0);
                i.data.custom_id = custom.into();
                i.user.id = user.into();
                i.channel_id = channel.into();
                i.message.id = message.into();
                i.message.channel_id = channel.into();
                press_button(&bot.http, &i, &data).await
            };
            assert!(!press(201, 900001).await);
            assert!(!press(200, 900002).await);
            assert!(queue_texts(&runtime, channel).await.is_empty());
            let (a, b) = tokio::join!(press(200, 900001), press(200, 900001));
            assert_ne!(a, b);
            let late = Arc::new(new_registry());
            let restarted = (case == "late").then(|| serve(root.path(), &late));
            if restarted.is_some() {
                tokio::task::yield_now().await;
                register_inject_runtime(&late, &[channel], Some(pool.clone())).await;
            }
            wait_for_closed_card(&bot, "끝났").await;
            assert!(!bot.every_write().last().unwrap().contains(hint));
            assert!(!root.path().join("virtual").exists());
            assert!(!root.path().join("handoff-display").exists());
            if case == "mac" {
                let restored: Value =
                    serde_json::from_slice(&std::fs::read(root.path().join("frame")).unwrap())
                        .unwrap();
                assert_eq!(
                    restored,
                    json!({"pid":41,"window_id":93,"x":4,"y":8,"width":500,"height":300})
                );
                assert_eq!(
                    std::fs::read_to_string(root.path().join("neighbor")).unwrap(),
                    "977"
                );
            }
            let (status, _) = open_card(app.as_ref().or(restarted.as_ref()).unwrap(), id).await;
            assert_eq!(status, StatusCode::GONE);
            let messages = queue_texts(&runtime, channel).await;
            assert_eq!(messages.len(), 1);
            assert!(messages[0].ends_with("Continue after checking the window."));
            drop((busy, app, runtime, gateway, restarted, _listener));
            pool.close().await;
            db.drop().await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn screen_open_distinguishes_driver_refusal_from_missing_window_pg() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let (app, pool, db, _, (runtime, bot)) = pg_app(dir, Fake::windows()).await;
        let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
        let _busy = crate::services::chat::status::hold_busy_channel(&runtime, 7_896_451).await;
        let card = json_body(create_link(&app).await).await;
        let id = card["close_id"].as_str().unwrap();
        for (marker, code, reason) in [
            ("list_windows.refuse", "session_ended", "거절"),
            ("bring_to_front.refuse", "permission_denied", "거절"),
            ("list_windows.fail", "", "연결"),
            ("closed", "", "창을 찾지 못했어요"),
        ] {
            std::fs::write(dir.join(marker), code).unwrap();
            let (status, body) = open_card(&app, id).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(body["error"], "screen_failed");
            assert!(body["message"].as_str().unwrap().contains(reason), "{body}");
            assert!(body["url"].is_null());
        }
        drop(app);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn security_prompt_opens_its_own_display_without_moving_it_pg() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let (app, pool, db, _, (runtime, bot)) = pg_app(dir, Fake::mac(dir)).await;
        let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
        let _busy = crate::services::chat::status::hold_busy_channel(&runtime, 7_896_451).await;
        remote_tool(dir);
        let mut body = card_request(false);
        body["human_only"] = json!("trust");
        let card = json_body(post_card(&app, body).await).await;
        let posted = bot.every_write().concat();
        assert!(posted.contains("이유 · 허용할지 직접 결정해 주세요."));
        let id = card["close_id"].as_str().unwrap();
        std::fs::write(dir.join("second"), []).unwrap();
        for (x, display) in [
            (100, Some("00000000-0000-4000-8000-000000000002")),
            (1180, Some("side")),
            (1300, Some("side")),
            (2300, Some("far")),
            (100, None),
        ] {
            let bounds = json!({"x":x,"y":10,"width":300,"height":200}).to_string();
            std::fs::write(dir.join("frame"), &bounds).unwrap();
            std::fs::write(
                dir.join("bring_to_front.refuse"),
                "security_prompt_protected",
            )
            .unwrap();
            if display.is_none() {
                std::fs::write(dir.join("offscreen"), []).unwrap();
            }
            let (status, opened) = open_card(&app, id).await;
            if let Some(display) = display {
                assert_eq!(status, StatusCode::OK, "{opened}");
                let url = format!("https://node-a.tail1234.ts.net:7443/display/{display}");
                assert_eq!(opened, json!({"url":url,"shared":true}));
            } else {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                let message = opened["message"].as_str().unwrap();
                assert!(message.contains("창을 찾지 못했어요"), "{message}");
            }
            assert_eq!(std::fs::read_to_string(dir.join("frame")).unwrap(), bounds);
        }
        let body = json!({"agent_id":"handoff-agent","id":id});
        let auth = [("authorization", BEARER)];
        let closed = send(&app, "POST", "/api/handoffs/close", LOCAL, &auth, body).await;
        assert_eq!(closed.status(), StatusCode::OK);
        wait_for_closed_card(&bot, "끝났").await;
        let log = std::fs::read_to_string(dir.join("driver.log")).unwrap();
        assert!(!log.contains("set_window_frame") && !log.contains("click"));
        assert!(!dir.join("added").exists());
        drop(app);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn ended_card_closes_only_a_finished_terminal_pg() {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        for (case, closes) in [("finished", true), ("running", false), ("restart", true)] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            let (app, pool, db, _, (_runtime, bot)) = pg_app(dir, Fake::mac(dir)).await;
            let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
            remote_tool(dir);
            let waiting = dir.join("handoff.command.done");
            let made = std::process::Command::new("mkfifo").arg(&waiting).status();
            assert!(made.unwrap().success());
            let mut body = card_request(false);
            body["terminal"] = json!(waiting);
            let card = json_body(post_card(&app, body).await).await;
            let id = card["close_id"].as_str().unwrap();
            let mut shell = closes.then(|| {
                let mut options = std::fs::OpenOptions::new();
                options
                    .read(true)
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK);
                options.open(&waiting).unwrap()
            });
            let other = tempfile::tempdir().unwrap();
            let serve = |root: &std::path::Path| {
                handoff_app(root, Some(pool.clone()), None, SERVING, Fake::mac(root))
            };
            let app = if case == "restart" {
                drop(app);
                serve(other.path())
            } else {
                app
            };
            let body = json!({"agent_id":"handoff-agent","id":id});
            let auth = [("authorization", BEARER)];
            let closed = send(&app, "POST", "/api/handoffs/close", LOCAL, &auth, body).await;
            assert_eq!(closed.status(), StatusCode::OK, "{case}");
            let restarted = (case == "restart").then(|| serve(dir));
            let gone = async || {
                (!waiting.exists())
                    .then_some(())
                    .ok_or_else(|| "pending".into())
            };
            crate::test_support::wait::poll_within(gone, WAIT_CAP, "release the terminal")
                .await
                .unwrap();
            if let Some(shell) = &mut shell {
                let mut word = [0; 16];
                let read = shell.read(&mut word).unwrap();
                assert_eq!(&word[..read], b"close\n", "{case}");
            }
            drop((app, restarted));
            pool.close().await;
            db.drop().await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_resized_virtual_display_refills_only_the_open_window_until_close_pg() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let (app, pool, db, fake, (_runtime, bot)) = pg_app(dir, Fake::mac(dir)).await;
        let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
        remote_tool(dir);
        let card = json_body(create_link(&app).await).await;
        let id = card["close_id"].as_str().unwrap();
        let frame = |x, y, width, height| json!({"pid":41,"window_id":93,"x":x,"y":y,"width":width,"height":height});
        let actual = || {
            std::fs::read(dir.join("frame"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        };
        let check = async |ready: &dyn Fn() -> bool, what: &str| {
            crate::test_support::wait::poll_within(
                async || ready().then_some(()).ok_or_else(|| "pending".into()),
                WAIT_CAP,
                what,
            )
            .await
            .unwrap();
        };
        let fits = || {
            std::fs::read_to_string(dir.join("driver.log"))
                .unwrap()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|call| call[0] == "set_window_frame" && call[1]["window_id"] == 93)
                .collect::<Vec<_>>()
        };
        for _ in 0..2 {
            let (status, opened) = open_card(&app, id).await;
            assert_eq!(status, StatusCode::OK, "{opened}");
            assert_eq!(opened["shared"], false);
        }
        assert_eq!(actual(), Some(frame(1200, 0, 720, 960)));
        let initial = fits().len();
        for (n, (width, height)) in [(1920, 1080), (1600, 900)].into_iter().enumerate() {
            std::fs::write(
                dir.join("next-resolution"),
                json!([width, height]).to_string(),
            )
            .unwrap();
            std::fs::rename(dir.join("next-resolution"), dir.join("resolution")).unwrap();
            check(
                &|| actual() == Some(frame(1200, 0, width, height)),
                "fill the resized display",
            )
            .await;
            let manual = frame(1200, 0, 900, 700);
            std::fs::write(dir.join("frame"), manual.to_string()).unwrap();
            let reads = || {
                fake.display_reads
                    .load(std::sync::atomic::Ordering::Relaxed)
            };
            let next = reads() + 2;
            check(&|| reads() >= next, "observe the unchanged display twice").await;
            assert_eq!(actual(), Some(manual));
            assert_eq!(fits().len(), initial + n + 1);
        }
        let watcher = fits().last().unwrap()[1]["session"]
            .as_str()
            .unwrap()
            .to_owned();
        let body = json!({"agent_id":"handoff-agent","id":id});
        let auth = [("authorization", BEARER)];
        let closed = send(&app, "POST", "/api/handoffs/close", LOCAL, &auth, body).await;
        assert_eq!(closed.status(), StatusCode::OK);
        wait_for_closed_card(&bot, "끝났").await;
        check(
            &|| dir.join(&watcher).with_extension("ended").exists(),
            "close the resize session",
        )
        .await;
        assert_eq!(actual(), Some(frame(4, 8, 500, 300)));
        assert_eq!(fits().len(), initial + 3);
        drop(app);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn second_card_takes_over_the_display_and_failure_keeps_the_card_pg() {
        use crate::services::chat::status::queue_texts;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let (app, pool, db, _, (runtime, bot)) = pg_app(dir, Fake::mac(dir)).await;
        let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
        let _busy = crate::services::chat::status::hold_busy_channel(&runtime, 7_896_451).await;
        remote_tool(dir);
        let mut body = card_request(false);
        body["task"] = json!("첫 요청");
        let first = json_body(post_card(&app, body.clone()).await).await;
        fake_ego(dir);
        std::fs::write(dir.join("space"), "other").unwrap();
        body["task"] = json!("둘째 요청");
        body["space"] = json!({"name":"Trip","tab":"p1"});
        let second = json_body(post_card(&app, body).await).await;
        let ids = [first, second].map(|card| card["close_id"].as_str().unwrap().to_owned());

        std::fs::write(dir.join("bring_to_front.fail"), []).unwrap();
        let (status, failed) = open_card(&app, &ids[0]).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(failed["agent_notified"], true);
        let asked = queue_texts(&runtime, 7_896_451).await;
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains(failed["message"].as_str().unwrap()));
        let (one, two) = tokio::join!(open_card(&app, &ids[0]), open_card(&app, &ids[0]));
        assert_eq!((one.0, two.0), (StatusCode::OK, StatusCode::OK));
        let log = std::fs::read_to_string(dir.join("driver.log")).unwrap();
        assert_eq!(log.matches("bring_to_front").count(), 3);

        std::fs::write(dir.join("busy"), []).unwrap();
        let (status, busy) = open_card(&app, &ids[1]).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(busy["message"].as_str().unwrap().contains("첫 요청"));
        std::fs::remove_file(dir.join("busy")).unwrap();
        let read = || -> Value {
            serde_json::from_slice(&std::fs::read(dir.join("handoff-display")).unwrap()).unwrap()
        };
        let before = read();
        let (status, opened) = open_card(&app, &ids[1]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            opened,
            json!({"url":"https://node-a.tail1234.ts.net:7443/display/virtual","shared":false})
        );
        let after = read();
        assert_eq!(std::fs::read_to_string(dir.join("space")).unwrap(), "open");
        assert_ne!(before["owner"], after["owner"]);
        assert_eq!(before["frame"], after["frame"]);
        let body = json!({"agent_id":"handoff-agent","id":ids[0]});
        let closed = send(
            &app,
            "POST",
            "/api/handoffs/close",
            LOCAL,
            &[("authorization", BEARER)],
            body,
        )
        .await;
        assert_eq!(closed.status(), StatusCode::OK);
        wait_for_closed_card(&bot, "끝났").await;
        assert!(dir.join("virtual").exists());
        assert_eq!(std::fs::read_to_string(dir.join("added")).unwrap(), "add\n");
        assert_eq!(queue_texts(&runtime, 7_896_451).await.len(), 1);

        std::fs::write(dir.join("unlisted"), []).unwrap();
        let body = json!({"agent_id":"handoff-agent","id":ids[1]});
        let auth = [("authorization", BEARER)];
        let closed = send(&app, "POST", "/api/handoffs/close", LOCAL, &auth, body).await;
        assert_eq!(closed.status(), StatusCode::OK);
        let settled = async |gone: &dyn Fn() -> bool, what: &str| {
            let sample = async || gone().then_some(()).ok_or_else(|| "pending".into());
            crate::test_support::wait::poll_within(sample, WAIT_CAP, what)
                .await
                .unwrap();
        };
        let cards = dir.join("runtime/handoff-cards");
        let no_cards = || std::fs::read_dir(&cards).unwrap().next().is_none();
        settled(&no_cards, "close the card while windows are unreadable").await;
        assert!(!dir.join("virtual").exists());
        assert_eq!(read()["frame"], before["frame"]);
        drop(app);
        std::fs::remove_file(dir.join("unlisted")).unwrap();
        let app = handoff_app(dir, Some(pool.clone()), None, SERVING, Fake::mac(dir));
        let no_record = || !dir.join("handoff-display").exists();
        settled(&no_record, "restore the display after a restart").await;
        let restored: Value =
            serde_json::from_slice(&std::fs::read(dir.join("frame")).unwrap()).unwrap();
        assert_eq!(restored, before["frame"]);
        drop(app);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn desktop_handoff_card_visibility_and_restart_pg() {
        use crate::services::chat::turn_admission::is_allowed_turn_sender;
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let channel = 7_896_451;
        let destination = channel.to_string();
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            "handoff-agent",
            Some(&destination),
            None,
        )
        .await;
        for (case, attach) in [
            ("shown", true),
            ("hidden", false),
            ("no picture", false),
            ("no driver", true),
            ("closed", true),
        ] {
            let root = tempfile::tempdir().unwrap();
            let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
            let bot = card_bot(&registry).await;
            let dispatch = MockDiscord::start().await;
            crate::services::chat::outbound::bot_http::clients(&registry)
                .set_utility_bot_http_for_tests(UtilityBotRole::Command, dispatch.http.clone())
                .await;
            let serve = || {
                handoff_app(
                    root.path(),
                    Some(pool.clone()),
                    Some(registry.clone()),
                    SERVING,
                    Fake::picture(case != "no picture"),
                )
            };
            let app = serve();
            if case == "no driver" {
                std::fs::remove_file(root.path().join("fake-cua")).unwrap();
            }
            let post = |body| {
                send(
                    &app,
                    "POST",
                    "/api/handoffs",
                    LOCAL,
                    &[("authorization", BEARER)],
                    body,
                )
            };
            let mut request = json!({"agent_id":"handoff-agent","provider":"claude","pid":41,"window_id":93,
                "task":"버튼을 눌러 주세요. 끝나면 완료를 눌러 주세요.","no_thumbnail":case == "hidden","resume_prompt":"private instructions"});
            request["tried"] = json!("private attempt");
            request["blocked"] = json!("기기 확인이 필요해요");
            if case == "shown" {
                assert_eq!(post(request.clone()).await.status(), StatusCode::CREATED);
                assert!(bot.every_write().is_empty());
            }
            request["channel_id"] = json!(destination);
            let response = post(request).await;
            if case == "no driver" {
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
                let refused = json_body(response).await;
                assert_eq!(refused["error"], "screen_failed");
                assert!(bot.every_write().is_empty());
                assert!(dispatch.every_write().is_empty());
                drop(app);
                continue;
            }
            assert_eq!(response.status(), StatusCode::CREATED);
            let body = json_body(response).await;
            let url = body["url"].as_str().unwrap();
            assert!(url.starts_with("http://node-a.tail1234.ts.net:8791/handoff/"));
            let id = u64::from(dispatch.port);
            let sender = [&dispatch, &bot]
                .into_iter()
                .find(|b| !b.every_write().is_empty())
                .unwrap();
            let author = u64::from(sender.port);
            let post = sender.every_write().remove(0);
            let body: Value = serde_json::from_str(post.splitn(3, ' ').nth(2).unwrap()).unwrap();
            let text = body["content"].as_str().unwrap();
            assert!(!is_allowed_turn_sender(&[id], Some(id), author, true, text));
            assert!(dispatch.every_write().is_empty());
            let writes = bot.requests_for(channel);
            assert!(writes == bot.every_write());
            let card = writes.iter().find(|w| w.contains(url)).unwrap();
            assert!(!card.contains("private attempt") && !card.contains("private instructions"));
            let edit = &card[card.find("{\"").unwrap()..];
            let mut edit: Value = serde_json::Deserializer::from_str(edit)
                .into_iter()
                .next()
                .unwrap()
                .unwrap();
            let button = edit["components"].take()[0]["components"][0].take();
            assert_eq!(
                (&button["style"], &button["label"], &button["url"]),
                (&json!(5), &json!("화면 열기"), &json!(url)),
                "{case}"
            );
            assert!(!edit.to_string().contains("/handoff/"), "{case}: {edit}");
            assert_eq!(edit["content"], "", "{case}");
            let embed = &edit["embeds"][0];
            assert_eq!(embed["title"], "버튼을 눌러 주세요.");
            assert_eq!(
                embed["description"],
                "끝나면 완료를 눌러 주세요.\n이유 · 기기 확인이 필요해요"
            );
            let footer = embed["footer"]["text"].as_str().unwrap();
            let time = footer.strip_prefix("ExampleApp · ").unwrap();
            assert!(
                chrono::NaiveTime::parse_from_str(time, "%H:%M까지").is_ok(),
                "{footer}"
            );
            assert_eq!(
                (
                    embed["thumbnail"]["url"] == "attachment://window.jpg",
                    card.contains("filename=\"window.jpg\"")
                ),
                (attach, attach),
                "{case}"
            );
            if case == "closed" {
                let secret = url.rsplit('/').next().unwrap();
                let phone = async |method, action| {
                    let path = format!("/api/handoff/{secret}/{action}");
                    send(&app, method, &path, TAILNET, &[], Value::Null)
                        .await
                        .status()
                };
                assert_eq!(phone("GET", "screen").await, StatusCode::OK);
                for (peer, agent, status) in [
                    (TAILNET, "handoff-agent", StatusCode::FORBIDDEN),
                    (LOCAL, "other-agent", StatusCode::FORBIDDEN),
                    (LOCAL, "handoff-agent", StatusCode::OK),
                    (LOCAL, "handoff-agent", StatusCode::OK),
                ] {
                    let auth = [("authorization", BEARER)];
                    let body = json!({"agent_id":agent,"id":secret});
                    let closed = send(&app, "POST", "/api/handoffs/close", peer, &auth, body).await;
                    assert_eq!(closed.status(), status, "{peer} {agent}");
                }
                wait_for_closed_card(&bot, "이제 필요 없어요").await;
                assert_eq!(phone("POST", "done").await, StatusCode::GONE);
                continue;
            }
            drop(app);
            let _next = serve();
            wait_for_closed_card(&bot, "다시 시작").await;
        }
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn desktop_handoff_removes_exposure_after_edit_failure_pg() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let channel = 7_896_451;
        for persistent in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let (app, pool, db, _, (runtime, bot)) = pg_app(root.path(), Fake::default()).await;
            let path = issue(&app).await;
            let link = path.strip_prefix("/api").unwrap();
            assert!(
                bot.requests_for(channel).iter().any(|card| {
                    card.contains(link) && card.contains("filename=\"window.jpg\"")
                })
            );
            drop((app, runtime, bot));
            let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
            let first = AtomicBool::new(true);
            let mock = MockDiscord::start_with(Arc::new(move |method, _| {
                (*method == axum::http::Method::PATCH
                    && (persistent || first.swap(false, Ordering::Relaxed)))
                .then(|| (403, json!({"code":50013,"message":"no access"})))
            }))
            .await;
            crate::services::chat::outbound::bot_http::clients(&registry)
                .set_utility_bot_http_for_tests(UtilityBotRole::Notify, mock.http.clone())
                .await;
            let _next = handoff_app(root.path(), None, Some(registry), SERVING, Fake::default());
            let result = crate::test_support::wait::poll_within(
                async || {
                    mock.successful_requests_for(channel)
                        .pop()
                        .ok_or_else(|| "card still exposed".into())
                },
                WAIT_CAP,
                "recover without PostgreSQL after card edit failure",
            )
            .await
            .unwrap();
            if persistent {
                assert!(result.starts_with("DELETE ") && result.contains("/messages/900001 "));
            } else {
                wait_for_closed_card(&mock, "다시 시작").await;
            }
            pool.close().await;
            db.drop().await;
        }
    }

    struct ScreenFixture {
        app: Router,
        pool: sqlx::PgPool,
        db: TestPostgresDb,
        store: crate::services::routines::RoutineStore,
        loader: crate::services::routines::RoutineScriptLoader,
        id: String,
    }

    impl ScreenFixture {
        async fn new(root: &std::path::Path, rounds: u8) -> Self {
            Self::scheduled(root, rounds, chrono::Utc::now()).await
        }

        async fn scheduled(
            root: &std::path::Path,
            rounds: u8,
            due: chrono::DateTime<chrono::Utc>,
        ) -> Self {
            use crate::services::routines::{NewRoutine, RoutineScriptLoader, RoutineStore};
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            crate::db::agents::insert_agent_channels_for_tests(
                &pool,
                "handoff-agent",
                Some("7896451"),
                None,
            )
            .await;
            let app = handoff_app(root, Some(pool.clone()), None, SERVING, Fake::default());
            let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
                Arc::new(pool.clone()),
                "UTC",
                4096,
            );
            let loader = RoutineScriptLoader::new().unwrap();
            let path = root.join("gate.js");
            std::fs::write(&path,r#"agentdesk.routines.register({
                name: "Screen gate",
                tick(ctx) {
                    const cp = ctx.checkpoint;
                    if (cp.round > 0 &&
                        (cp.id !== ctx.run.id || ctx.trigger?.source !== "human_gate" ||
                         ctx.trigger.type !== "screen" || ctx.trigger.outcome !== "done" ||
                         ctx.trigger.generation !== cp.round)) throw Error("wrong screen continuation");
                    if (cp.round === cp.rounds) return {action:"complete",result:{id:ctx.run.id, trigger:ctx.trigger, checkpoint:cp}};
                    return {action:"pause",human_gate:{type:"screen"},checkpoint:{round:cp.round+1,rounds:cp.rounds,id:ctx.run.id}};
                }
            });"#).unwrap();
            let script_ref = loader.load_script(root, &path).unwrap();
            let routine = store
                .attach_routine(NewRoutine {
                    description: None,
                    is_test: false,
                    agent_id: Some("handoff-agent".into()),
                    fallback_agent_id: None,
                    max_retries: None,
                    script_ref: Some(script_ref),
                    name: "Screen gate".into(),
                    status: None,
                    execution_strategy: "fresh".into(),
                    schedule: None,
                    next_due_at: Some(due),
                    checkpoint: Some(json!({"round":0,"rounds":rounds})),
                    discord_thread_id: None,
                    timeout_secs: None,
                    post_prompt: None,
                    source_message_url: None,
                })
                .await
                .unwrap();
            Self {
                app,
                pool,
                db,
                store,
                loader,
                id: routine.id,
            }
        }

        async fn tick(&self) -> crate::services::routines::runtime::RoutineRunOutcome {
            let (count, mut results) = crate::services::routines::test_support::run_due_tick(
                &self.store,
                &self.loader,
                None,
                None,
                1,
                false,
            )
            .await
            .unwrap();
            assert_eq!((count, results.len()), (1, 1));
            results.pop().unwrap()
        }

        async fn reference(&self) -> crate::services::routines::store::ScreenWaitRef {
            let response = send(
                &self.app,
                "GET",
                &format!("/api/routines/{}/runs", self.id),
                LOCAL,
                &[("authorization", BEARER)],
                Value::Null,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = json_body(response).await;
            let row = &body["runs"][0];
            assert_eq!(row["status"], "paused", "{row}");
            assert!(row["finished_at"].is_null() && row["lease_expires_at"].is_null());
            serde_json::from_value(row["routine_wait"].clone()).unwrap()
        }

        async fn request(
            &self,
            agent: &str,
            wait: &crate::services::routines::store::ScreenWaitRef,
        ) -> axum::response::Response {
            send(
                &self.app,
                "POST",
                "/api/handoffs",
                LOCAL,
                &[("authorization", BEARER)],
                json!({"agent_id":agent,"pid":41,"window_id":93,"routine_wait":wait,"human_only":"verification"}),
            )
            .await
        }

        async fn link(&self, wait: &crate::services::routines::store::ScreenWaitRef) -> String {
            let response = self.request("handoff-agent", wait).await;
            assert_eq!(response.status(), StatusCode::CREATED);
            let issued = json_body(response).await;
            let id = issued["url"].as_str().unwrap().rsplit('/').next().unwrap();
            let path = format!("/api/handoff/{id}");
            let first = send(
                &self.app,
                "GET",
                &format!("{path}/screen"),
                TAILNET,
                &[],
                Value::Null,
            )
            .await;
            assert_eq!(first.status(), StatusCode::OK);
            format!("{path}/done")
        }

        async fn done(&self, path: &str) -> axum::response::Response {
            send(&self.app, "POST", path, TAILNET, &[], json!({})).await
        }

        async fn dispose(self) {
            self.pool.close().await;
            self.db.drop().await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn desktop_handoff_screen_gate_early_expiry_preserves_booking_pg() {
        let root = tempfile::tempdir().unwrap();
        let future = chrono::Utc::now() + chrono::Duration::hours(2);
        let fx = ScreenFixture::scheduled(root.path(), 1, future).await;
        let booked = fx
            .store
            .get_routine(&fx.id)
            .await
            .unwrap()
            .unwrap()
            .next_due_at
            .unwrap();
        let run = fx.store.claim_run_now(&fx.id).await.unwrap().unwrap();
        crate::services::routines::execute_claimed_script_run(
            &fx.store, &fx.loader, None, run, false, None,
        )
        .await
        .unwrap()
        .unwrap();
        let done = fx.link(&fx.reference().await).await;
        assert_eq!(
            fx.store
                .expire_screen_waits(Some(future - chrono::Duration::hours(1)))
                .await
                .unwrap(),
            1
        );
        assert_eq!(fx.done(&done).await.status(), StatusCode::GONE);
        let screen = send(
            &fx.app,
            "GET",
            &done.replace("/done", "/screen"),
            TAILNET,
            &[],
            Value::Null,
        )
        .await;
        let routine = fx.store.get_routine(&fx.id).await.unwrap().unwrap();
        assert_eq!(
            (screen.status(), routine.next_due_at),
            (StatusCode::GONE, Some(booked))
        );
        fx.dispose().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn desktop_handoff_screen_gate_resumes_same_run_once_pg() {
        let root = tempfile::tempdir().unwrap();
        let fx = ScreenFixture::new(root.path(), 1).await;
        let paused = fx.tick().await;
        assert_eq!(paused.status, "paused");
        let reference = fx.reference().await;
        assert_eq!(
            (&reference.run_id, reference.generation),
            (&paused.run_id, 1)
        );
        assert_eq!(
            fx.request("other-agent", &reference).await.status(),
            StatusCode::GONE
        );
        for prompt in [Value::Null, json!("ordinary input")] {
            let response = send(&fx.app, "POST", "/api/handoffs", LOCAL, &[("authorization", BEARER)],
                json!({"agent_id":"handoff-agent","pid":41,"window_id":93,"routine_wait":reference,"human_only":"verification","resume_prompt":prompt})).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let done = fx.link(&reference).await;
        assert_eq!(
            fx.request("handoff-agent", &reference).await.status(),
            StatusCode::GONE
        );
        let stranger = send(&fx.app, "POST", &done, OTHER_DEVICE, &[], json!({})).await;
        assert_eq!(stranger.status(), StatusCode::GONE);
        assert!(
            !fx.store
                .resume_routine(&fx.id, None, Default::default())
                .await
                .unwrap()
        );
        assert!(
            !fx.store
                .pause_routine(&fx.id, Default::default())
                .await
                .unwrap()
        );
        let (a, b) = tokio::join!(fx.done(&done), fx.done(&done));
        let (ok, duplicate) = if a.status() == StatusCode::OK {
            (a, b)
        } else {
            (b, a)
        };
        assert_eq!(
            (ok.status(), duplicate.status()),
            (StatusCode::OK, StatusCode::GONE)
        );
        assert_eq!(json_body(ok).await["resume_status"], "delivered");
        let restart =
            crate::services::routines::RoutineStore::new_with_timezone_and_checkpoint_limit(
                Arc::new(fx.pool.clone()),
                "UTC",
                4096,
            );
        assert_eq!(
            restart
                .expire_screen_waits(Some(chrono::Utc::now() + chrono::Duration::hours(1)))
                .await
                .unwrap(),
            0
        );
        assert!(
            restart
                .claim_placed_due_runs(1, async |_| Ok(false))
                .await
                .unwrap()
                .is_empty()
        );
        let (a, b) = tokio::join!(restart.claim_due_runs(1), fx.store.claim_due_runs(1));
        let claims: Vec<_> = a.unwrap().into_iter().chain(b.unwrap()).collect();
        assert_eq!(claims.len(), 1);
        let (_, outcomes) = crate::services::routines::execute_due_runs(
            &restart, &fx.loader, None, None, None, false, claims,
        )
        .await;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(
            (&outcomes[0].run_id, outcomes[0].status.as_str()),
            (&reference.run_id, "succeeded")
        );
        let result = outcomes[0].result_json.as_ref().unwrap();
        assert_eq!(result["id"], reference.run_id.as_str());
        assert_eq!(result["checkpoint"]["round"].as_f64(), Some(1.0));
        let generation = &result["trigger"]["generation"];
        assert_eq!(generation.as_f64(), Some(1.0));
        assert_eq!(
            result["trigger"],
            json!({"source":"human_gate","type":"screen","outcome":"done","generation":generation})
        );
        assert!(restart.claim_due_runs(1).await.unwrap().is_empty());
        assert_eq!(restart.list_runs(&fx.id, 10).await.unwrap().len(), 1);
        let inputs: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM intake_outbox)+(SELECT count(*) FROM message_outbox)",
        )
        .fetch_one(&fx.pool)
        .await
        .unwrap();
        assert_eq!(inputs, 0);
        fx.dispose().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn desktop_handoff_screen_gate_restart_expires_and_rejects_stale_done_pg() {
        let root = tempfile::tempdir().unwrap();
        let mut fx = ScreenFixture::new(root.path(), 2).await;
        assert_eq!(fx.tick().await.status, "paused");
        let lost = fx.reference().await;
        let done = fx.link(&lost).await;
        fx.app = handoff_app(
            root.path(),
            Some(fx.pool.clone()),
            None,
            SERVING,
            Fake::default(),
        );
        assert_eq!(fx.done(&done).await.status(), StatusCode::GONE);
        assert_eq!(
            fx.request("handoff-agent", &lost).await.status(),
            StatusCode::GONE
        );
        let due: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT screen_expires_at FROM routine_runs WHERE id=$1")
                .bind(&lost.run_id)
                .fetch_one(&fx.pool)
                .await
                .unwrap();
        assert_eq!(
            fx.store
                .expire_screen_waits(Some(due - chrono::Duration::microseconds(1)))
                .await
                .unwrap(),
            0
        );
        let mut owner = fx.pool.begin().await.unwrap();
        sqlx::query("SELECT id FROM routines WHERE id=$1 FOR UPDATE")
            .bind(&fx.id)
            .fetch_one(&mut *owner)
            .await
            .unwrap();
        let skipped = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            fx.store.expire_screen_waits(Some(due)),
        )
        .await
        .expect("expiry must skip a locked routine")
        .unwrap();
        assert_eq!(skipped, 0);
        owner.rollback().await.unwrap();
        assert_eq!(fx.store.expire_screen_waits(Some(due)).await.unwrap(), 1);
        let closed = fx.store.list_runs(&fx.id, 1).await.unwrap().pop().unwrap();
        assert_eq!(closed.status, "skipped");
        assert_eq!(closed.result_json.unwrap()["reason"], "screen_expired");
        assert!(closed.finished_at.is_some() && closed.routine_wait.is_none());
        let routine = fx.store.get_routine(&fx.id).await.unwrap().unwrap();
        assert!(routine.in_flight_run_id.is_none() && routine.next_due_at.is_none());
        assert_eq!(routine.checkpoint.unwrap()["round"], 0);
        let new_run = fx.store.claim_run_now(&fx.id).await.unwrap().unwrap();
        assert_ne!(new_run.run_id, lost.run_id);
        let paused = crate::services::routines::execute_claimed_script_run(
            &fx.store, &fx.loader, None, new_run, false, None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(paused.status, "paused");
        let first = fx.reference().await;
        assert_eq!(
            fx.request("handoff-agent", &lost).await.status(),
            StatusCode::GONE
        );
        let done = fx.link(&first).await;
        assert_eq!(fx.done(&done).await.status(), StatusCode::OK);
        let second_pause = fx.tick().await;
        assert_eq!(second_pause.run_id, first.run_id);
        let second = fx.reference().await;
        assert_eq!((first.generation, second.generation), (1, 2));
        assert_ne!(first.handoff_ref, second.handoff_ref);
        let done = fx.link(&second).await;
        assert!(!first.complete(&fx.pool, "handoff-agent").await.unwrap());
        assert!(fx.store.claim_due_runs(1).await.unwrap().is_empty());
        assert_eq!(fx.done(&done).await.status(), StatusCode::OK);
        let outcome = fx.tick().await;
        assert_eq!(
            (outcome.run_id, outcome.status),
            (second.run_id, "succeeded".to_owned())
        );
        assert_eq!(
            outcome.result_json.unwrap()["trigger"]["generation"].as_f64(),
            Some(2.0)
        );
        fx.dispose().await;
    }

    pub(in crate::server::routes) async fn complete_remote(
        state: AppState,
        channel: u64,
        expected: &str,
    ) {
        let root = tempfile::tempdir().unwrap();
        let _bot = card_bot(state.health_registry.as_deref().unwrap()).await;
        let app = with_driver(root.path(), state, SERVING, Fake::default());
        let create = json!({"agent_id":"agent","channel_id":channel.to_string(),"provider":"claude",
            "pid":41,"window_id":93,"human_only":"verification","resume_prompt":"continue"});
        complete(&app, create, &[], expected).await;
    }

    async fn open_card(app: &Router, id: &str) -> (StatusCode, Value) {
        let path = format!("/api/handoff/{id}/screen");
        let response = send(app, "POST", &path, TAILNET, &[], Value::Null).await;
        (response.status(), json_body(response).await)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn only_a_registered_server_forwards_a_handoff_or_clear_without_a_token_pg() {
        use crate::server::routes::agents_input_result::tests::{registered_node, trust_peer};
        use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
        const HUB_IP: &str = "100.64.0.11";
        let roots = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            "handoff-agent",
            Some("7896451"),
            None,
        )
        .await;
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let _runtime = register_inject_runtime(&registry, &[7_896_451], Some(pool.clone())).await;
        let bot = card_bot(&registry).await;
        let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
        let _wakeup = crate::services::chat::pg_wakeup::listening_for_tests(&pool).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let _allowed = allow_loopback_for_test(address);
        let hub_address = format!("{HUB_IP}:8791").parse().unwrap();
        let mut owner = registered_node(&pool, "owner", address, false).await;
        let mut hub = registered_node(&pool, "hub", hub_address, false).await;
        trust_peer(&mut hub, &owner);
        trust_peer(&mut owner, &hub);
        let serve = |root: &std::path::Path, mut config: crate::config::Config| {
            let mut state = state(root);
            config.data.dir = root.join("data");
            config.discord.owner_id = Some(200);
            state.cluster_instance_id = config.cluster.instance_id.clone();
            state.config = Arc::new(config);
            state.pg_pool = Some(pool.clone());
            state.health_registry = Some(registry.clone());
            with_driver(root, state, SERVING, Fake::windows())
        };
        let owner = serve(roots[0].path(), owner);
        let hub = serve(roots[1].path(), hub);
        let created = send(
            &owner,
            "POST",
            "/api/handoffs",
            LOCAL,
            &[],
            card_request(true),
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let created = json_body(created).await;
        let id = created["close_id"].as_str().unwrap();
        let screen = format!("/api/handoff/{id}/screen");
        let foreground = roots[0].path().join("foreground");

        let clear = "/api/channels/7896452/clear";
        let idle = json!({"reason": "node move", "provider": "codex", "idle_family": [7_896_452]});
        for (peer, by, sources) in [
            (LOCAL, "hub", vec!["100.64.0.13"]),
            (LOCAL, "stranger", vec![HUB_IP]),
            (LOCAL, "hub", vec!["100.64.0.13, 100.64.0.11"]),
            (LOCAL, "hub", vec![HUB_IP, HUB_IP]),
            (OTHER_DEVICE, "hub", vec![HUB_IP]),
            (OTHER_DEVICE, "hub", vec![]),
        ] {
            let mut headers = vec![
                ("x-agentdesk-forwarded-by", by),
                ("x-agentdesk-session-owner", "owner"),
            ];
            headers.extend(sources.iter().map(|source| ("x-forwarded-for", *source)));
            let refused = send(&owner, "POST", clear, peer, &headers, idle.clone()).await;
            assert_eq!(
                json_body(refused).await["error"],
                "unverified forwarded clear",
                "{peer} {by} {sources:?}"
            );
            if sources.is_empty() {
                continue;
            }
            let refused = send(&owner, "POST", &screen, peer, &headers, Value::Null).await;
            assert_eq!(
                refused.status(),
                StatusCode::FORBIDDEN,
                "{peer} {by} {sources:?}"
            );
        }
        assert!(!foreground.exists());
        let headers = [
            ("x-agentdesk-forwarded-by", "hub"),
            ("x-agentdesk-session-owner", "owner"),
            ("x-forwarded-for", HUB_IP),
        ];
        let passed = send(&owner, "POST", clear, LOCAL, &headers, idle).await;
        assert_eq!(passed.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            json_body(passed).await["error"],
            "health registry unavailable in this runtime"
        );

        let proxied = owner
            .layer(axum::middleware::map_request(
                |mut request: Request<Body>| async move {
                    let source = header::HeaderValue::from_static(HUB_IP);
                    request.headers_mut().insert("x-forwarded-for", source);
                    request
                },
            ))
            .layer(axum::Extension(ConnectInfo(
                LOCAL.parse::<std::net::SocketAddr>().unwrap(),
            )));
        let server = tokio::spawn(async move { axum::serve(listener, proxied).await.unwrap() });
        let (status, opened) = open_card(&hub, id).await;
        assert_eq!(status, StatusCode::OK, "{opened}");
        assert_eq!(std::fs::read_to_string(&foreground).unwrap(), "93");
        let other = send(&hub, "POST", &screen, OTHER_DEVICE, &[], Value::Null).await;
        assert_eq!(json_body(other).await["error"], "handoff_other_device");
        assert_eq!(open_card(&hub, id).await.0, StatusCode::OK);
        server.abort();
        drop(hub);
        pool.close().await;
        db.drop().await;
    }

    async fn create_link(app: &Router) -> axum::response::Response {
        create_card(app, false).await
    }

    fn card_request(no_thumbnail: bool) -> Value {
        json!({
            "agent_id": "handoff-agent", "channel_id": "7896451", "provider": "claude",
            "pid": 41, "window_id": 93, "human_only": "verification", "resume_prompt": "Continue after checking the window.",
            "no_thumbnail": no_thumbnail
        })
    }

    async fn create_card(app: &Router, no_thumbnail: bool) -> axum::response::Response {
        post_card(app, card_request(no_thumbnail)).await
    }

    async fn post_card(app: &Router, body: Value) -> axum::response::Response {
        send(
            app,
            "POST",
            "/api/handoffs",
            LOCAL,
            &[("authorization", BEARER)],
            body,
        )
        .await
    }

    #[tokio::test(flavor = "current_thread")]
    async fn desktop_handoff_restart_during_capture_never_publishes_link_pg() {
        let root = tempfile::tempdir().unwrap();
        let (app, pool, db, _, runtime) = pg_app(root.path(), Fake::default()).await;
        let address = root.path().join("get_window_state.sock");
        let listener = tokio::net::UnixListener::bind(&address).unwrap();
        let request = create_link(&app);
        let restart = async {
            use tokio::io::AsyncWriteExt;
            let mut gate = driver_call(&listener).await;
            std::fs::write(root.path().join("restart_pending"), b"nonce=fixture\n").unwrap();
            gate.write_all(b"+").await.unwrap();
        };
        let (response, ()) = tokio::join!(request, restart);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = json_body(response).await;
        assert_eq!(body["error"], "handoff_restart_pending");
        assert!(body.get("url").is_none());
        let calls: Vec<Value> = std::fs::read_to_string(root.path().join("driver.log"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let names: Vec<_> = calls.iter().map(|call| call[0].as_str().unwrap()).collect();
        assert!(names.contains(&"get_window_state"), "{names:?}");
        assert_eq!(names.last().copied(), Some("end_session"), "{names:?}");
        let session = &calls[0][1]["session"];
        assert!(calls.iter().all(|call| &call[1]["session"] == session));
        assert_eq!(
            json_body(
                send(
                    &app,
                    "GET",
                    "/api/handoffs",
                    LOCAL,
                    &[("authorization", BEARER)],
                    Value::Null
                )
                .await
            )
            .await["active"],
            0
        );
        drop(app);
        drop(runtime);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn handoff_codex_local_completion_queues_exactly_one_input_pg() {
        use crate::domain::provider::ProviderKind;
        use crate::services::chat::status::{
            hold_busy_channel, queue_texts, register_inject_runtime_for_provider,
        };

        let root = tempfile::tempdir().unwrap();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let channel = 1_016_005_u64;
        let destination = channel.to_string();
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            "handoff-agent",
            None,
            Some(&destination),
        )
        .await;
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let runtime = register_inject_runtime_for_provider(
            &registry,
            &[channel],
            Some(pool.clone()),
            ProviderKind::Codex,
        )
        .await;
        let busy = hold_busy_channel(&runtime, channel).await;
        let release = Arc::new(tokio::sync::Barrier::new(2));
        let paused = release.clone();
        let bot = MockDiscord::start_with_request(move |method, _, body| {
            let closing = *method == axum::http::Method::PATCH
                && String::from_utf8_lossy(body).contains("끝났");
            let paused = paused.clone();
            async move {
                if closing {
                    await_within(paused.wait(), WAIT_CAP).await;
                }
                None
            }
        })
        .await;
        crate::services::chat::outbound::bot_http::clients(&registry)
            .set_utility_bot_http_for_tests(UtilityBotRole::Notify, bot.http.clone())
            .await;
        let app = handoff_app(
            root.path(),
            Some(pool.clone()),
            Some(registry),
            SERVING,
            Fake::default(),
        );
        let create = json!({"agent_id":"handoff-agent","channel_id":destination,"provider":"codex","pid":41,"window_id":93,"resume_prompt":"continue exact channel"});
        let auth = [("authorization", BEARER)];
        for fields in [
            json!({}),
            json!({"tried":"  ", "blocked":"차단됨"}),
            json!({"tried":"저장", "blocked":" "}),
            json!({"tried":"저장", "blocked":"앞\n뒤"}),
            json!({"tried":"저장", "blocked":"가".repeat(101)}),
            json!({"tried":"저장", "blocked":"취소됨", "human_only":"trust"}),
            json!({"human_only":"password"}),
            json!({"human_only":"terms"}),
            json!({"human_only":"other"}),
        ] {
            let mut request = create.clone();
            request
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            let refused = send(&app, "POST", "/api/handoffs", LOCAL, &auth, request).await;
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
            let refused = json_body(refused).await;
            assert_eq!(refused["error"], "handoff_reason_required");
            assert!(refused["message"].as_str().unwrap().contains(
                "autofill-login 스킬로 먼저 해 본다. 맥북과 맥미니 중 1Password 가 풀려 있는 쪽을 쓴다"
            ));
        }
        assert!(bot.every_write().is_empty());
        let mut create = create;
        create["human_only"] = json!("verification");
        complete(&app, create, &auth, "delivered").await;
        let writes = bot.requests_for(channel);
        assert!(
            writes
                .iter()
                .any(|w| w.contains("/handoff/") && w.contains("본인 인증"))
        );
        assert!(writes.iter().all(|w| !w.contains("continue exact channel")));
        let messages = queue_texts(&runtime, channel).await;
        await_within(release.wait(), WAIT_CAP).await;
        wait_for_closed_card(&bot, "끝났").await;
        assert_eq!(
            messages.as_slice(),
            [
                "[도움 요청 · 완료] 화면을 다시 확인하고 이어서 진행해 주세요.\ncontinue exact channel"
            ]
        );
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM imsg_reply_obligations WHERE channel_id=$1 AND origin_id LIKE 'handoff:%' AND source='external' AND admission='admitted'").bind(destination).fetch_one(&pool).await.unwrap();
        assert_eq!(rows, 1);
        drop(busy);
        drop(app);
        drop(runtime);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn handoff_done_starts_a_cold_thread_once_and_closes_the_card_pg() {
        use crate::domain::{ids::ChannelId, provider::ProviderKind};
        use crate::services::chat::admin_host_guard::tests::api_child;
        use crate::services::chat::status::{
            inject_hook, queue_texts,
            test_support::{HeadlessHost, admit_child_thread},
        };
        use crate::services::tui_o::cutover::intake_route::provider_kind;

        if !api_child(concat!(
            module_path!(),
            "::handoff_done_starts_a_cold_thread_once_and_closes_the_card_pg"
        )) {
            return;
        }
        for (provider, parent) in [
            (ProviderKind::Codex, 1_286_001),
            (ProviderKind::Claude, 1_286_011),
        ] {
            let parent = ChannelId::new(parent);
            let thread = ChannelId::new(parent.get() + 1);
            let host = HeadlessHost::with_thread(parent, thread, provider.clone()).await;
            let hosts = crate::config::session_hosts::force_for_test(
                Some("test-node"),
                &[(parent.get(), "test-node")],
            );
            let admitted =
                admit_child_thread(parent, thread, provider_kind(provider.as_str()).unwrap());
            host.shared.settings.write().await.owner_user_id = Some(200);
            sqlx::query(
                "INSERT INTO agents (id, name, provider, discord_channel_id)
                 VALUES ('handoff-agent', 'handoff-agent', $1, $2)",
            )
            .bind(provider.as_str())
            .bind(parent.to_string())
            .execute(&host.pool)
            .await
            .unwrap();
            let bot = card_bot(&host.registry).await;
            let root = tempfile::tempdir().unwrap();
            let app = handoff_app(
                root.path(),
                Some(host.pool.clone()),
                Some(host.registry.clone()),
                SERVING,
                Fake::default(),
            );
            for channel in [parent, thread] {
                inject_hook::start_without_gateway(channel.get());
            }
            let mut create = card_request(true);
            create["channel_id"] = json!(thread.to_string());
            create["provider"] = json!(provider.as_str());
            complete(&app, create, &[("authorization", BEARER)], "delivered").await;
            wait_for_closed_card(&bot, "끝났").await;
            assert_eq!(
                inject_hook::started_inputs(thread.get()),
                [
                    "[도움 요청 · 완료] 화면을 다시 확인하고 이어서 진행해 주세요.\nContinue after checking the window."
                ],
                "{provider:?}"
            );
            assert!(inject_hook::started_inputs(parent.get()).is_empty());
            for channel in [parent, thread] {
                assert!(queue_texts(&host.shared, channel.get()).await.is_empty());
                inject_hook::clear(channel.get());
            }
            drop((app, admitted, hosts));
            host.close().await;
        }
    }

    async fn complete(app: &Router, create: Value, headers: &[(&str, &str)], expected: &str) {
        let created = send(app, "POST", "/api/handoffs", LOCAL, headers, create).await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let body = json_body(created).await;
        let id = body["url"].as_str().unwrap().rsplit('/').next().unwrap();
        let path = format!("/api/handoff/{id}");
        let screen = send(
            app,
            "GET",
            &format!("{path}/screen"),
            TAILNET,
            &[],
            Value::Null,
        )
        .await;
        assert_eq!(screen.status(), StatusCode::OK);
        let done = format!("{path}/done");
        let submit = || send(app, "POST", &done, TAILNET, &[], json!({}));
        let (left, right) = tokio::join!(submit(), submit());
        let (accepted, refused) = if left.status() == StatusCode::OK {
            (left, right)
        } else {
            (right, left)
        };
        assert_eq!(refused.status(), StatusCode::GONE);
        assert_eq!(accepted.status(), StatusCode::OK);
        let result = json_body(accepted).await;
        assert_eq!(result["resume_status"], expected, "{result}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn handoff_done_after_restart_reaches_only_the_original_session_once_pg() {
        use crate::services::chat::status::{hold_busy_channel, queue_texts};
        let root = tempfile::tempdir().unwrap();
        let (app, pool, db, _, guards) = pg_app(root.path(), Fake::default()).await;
        let channel = 7_896_451;
        let link = issue(&app).await;
        let screen = format!("{link}/screen");
        let first = send(&app, "GET", &screen, TAILNET, &[], Value::Null).await;
        assert_eq!(first.status(), StatusCode::OK);
        drop(app);
        drop(guards);
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let runtime = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
        let busy = hold_busy_channel(&runtime, channel).await;
        let bot = card_bot(&registry).await;
        let app = handoff_app(
            root.path(),
            Some(pool.clone()),
            Some(registry),
            SERVING,
            Fake::default(),
        );
        wait_for_closed_card(&bot, "다시 시작").await;
        assert_eq!(
            send(&app, "GET", &screen, TAILNET, &[], Value::Null)
                .await
                .status(),
            StatusCode::GONE
        );
        let done = format!("{link}/done");
        let stranger = send(&app, "POST", &done, OTHER_DEVICE, &[], json!({})).await;
        assert_eq!(stranger.status(), StatusCode::GONE);
        let single = db.connect_and_migrate_with_max_connections(1).await;
        let cold = handoff_app(
            root.path(),
            Some(single.clone()),
            None,
            SERVING,
            Fake::default(),
        );
        let unavailable = send(&cold, "POST", &done, TAILNET, &[], json!({})).await;
        assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
        drop(cold);
        single.close().await;
        assert!(queue_texts(&runtime, channel).await.is_empty());
        let submit = || send(&app, "POST", &done, TAILNET, &[], json!({}));
        let (a, b) = tokio::join!(submit(), submit());
        let mut statuses = [a.status(), b.status()];
        statuses.sort();
        let messages = queue_texts(&runtime, channel).await;
        let accepted = if a.status() == StatusCode::OK { a } else { b };
        let result = json_body(accepted).await;
        drop(busy);
        drop(app);
        drop(runtime);
        pool.close().await;
        db.drop().await;
        assert_eq!(statuses, [StatusCode::OK, StatusCode::GONE]);
        assert_eq!(result["resume_status"], "delivered");
        assert_eq!(messages.len(), 1);
        assert!(
            messages
                .last()
                .unwrap()
                .ends_with("Continue after checking the window.")
        );
    }

    async fn issue(app: &Router) -> String {
        let response = create_link(app).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let url = json_body(response).await["url"]
            .as_str()
            .unwrap()
            .to_owned();
        let id = url
            .strip_prefix("http://100.64.0.11:8791/handoff/")
            .unwrap()
            .to_owned();
        assert_eq!(id.len(), 22);
        format!("/api/handoff/{id}")
    }

    async fn connect(
        app: &Router,
        link: &str,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let peer = ConnectInfo(TAILNET.parse::<std::net::SocketAddr>().unwrap());
        let service = app.clone().layer(axum::Extension(peer)).into_make_service();
        let task = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        let request = || {
            format!("ws://{addr}{link}/stream")
                .into_client_request()
                .unwrap()
        };
        for (name, value) in [
            ("origin", "https://foreign.example"),
            ("sec-fetch-site", "cross-site"),
            ("x-forwarded-for", "100.64.0.12"),
        ] {
            let mut foreign = request();
            foreign.headers_mut().insert(name, value.parse().unwrap());
            let refused = await_within(tokio_tungstenite::connect_async(foreign), WAIT_CAP).await;
            assert!(
                matches!(refused, Err(tokio_tungstenite::tungstenite::Error::Http(ref response)) if response.status() == StatusCode::FORBIDDEN),
                "{name}"
            );
        }
        let mut req = request();
        req.headers_mut()
            .insert(header::ORIGIN, format!("http://{addr}").parse().unwrap());
        let (socket, _) = await_within(tokio_tungstenite::connect_async(req), WAIT_CAP)
            .await
            .unwrap();
        task.abort();
        socket
    }

    #[test]
    fn desktop_handoff_link_drives_one_window_resumes_once_and_closes_pg() {
        crate::config::snapshot_reader_support::isolated(check_window_link_and_expiry);
    }

    #[tokio::main(flavor = "current_thread")]
    async fn check_window_link_and_expiry() {
        let _runtime =
            crate::config::session_hosts::screen_test_support::Screen::new([(7_896_451, "claude")]);
        let root = tempfile::tempdir().unwrap();
        let (app, pool, db, capture, guards) = pg_app(root.path(), Fake::default()).await;
        let link = issue(&app).await;
        let auth = [("authorization", BEARER)];
        let active = async || {
            json_body(send(&app, "GET", "/api/handoffs", LOCAL, &auth, Value::Null).await).await["active"].clone()
        };
        assert_eq!(active().await, 1);
        let at = |op: &str| format!("{link}/{op}");

        let first = send(&app, "GET", &at("screen"), TAILNET, &[], Value::Null).await;
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(first.headers()[header::CONTENT_TYPE], "image/jpeg");
        for (op, method, body) in [
            ("screen", "GET", Value::Null),
            ("input", "POST", json!({"u": 0.5, "v": 0.5})),
            ("done", "POST", json!({})),
        ] {
            let stranger = send(&app, method, &at(op), OTHER_DEVICE, &[], body).await;
            assert_eq!(stranger.status(), StatusCode::GONE, "{op}");
        }
        let other_browser = send(&app, "GET", &at("screen"), TAILNET, &[], Value::Null).await;
        assert_eq!(other_browser.status(), StatusCode::OK);

        for (method, op) in [
            ("GET", "frame"),
            ("GET", "stream"),
            ("POST", "input"),
            ("POST", "done"),
        ] {
            let old = format!("{}/{op}", link.replace("/handoff/", "/handoffs/"));
            let removed = send(&app, method, &old, TAILNET, &[], json!({})).await;
            assert_eq!(removed.status(), StatusCode::NOT_FOUND, "{old}");
        }

        let mut stream = connect(&app, &link).await;
        let first_frame = await_within(stream.next(), WAIT_CAP)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            first_frame,
            Message::Binary(vec![0xff, 0xd8, 3, 0xff, 0xd9].into())
        );
        let mut ticks = tokio::time::interval(std::time::Duration::from_secs_f64(1.0 / 30.0));
        for width in 34..64 {
            ticks.tick().await;
            capture.resize(width);
            let frame = await_within(stream.next(), WAIT_CAP)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                frame,
                Message::Binary(vec![0xff, 0xd8, width as u8, 0xff, 0xd9].into())
            );
        }
        for width in 4..=33 {
            capture.resize(width);
        }
        let latest = await_within(stream.next(), WAIT_CAP)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            latest,
            Message::Binary(vec![0xff, 0xd8, 33, 0xff, 0xd9].into())
        );
        let mut replaced = std::mem::replace(&mut stream, connect(&app, &link).await);
        assert!(matches!(
            await_within(stream.next(), WAIT_CAP).await,
            Some(Ok(Message::Binary(_)))
        ));
        let replaced_close = await_within(replaced.next(), WAIT_CAP).await;
        let tap = json!({"u": 1.0, "v": 0.0});
        let tapped = send(&app, "POST", &at("input"), TAILNET, &[], tap.clone()).await;
        assert_eq!(tapped.status(), StatusCode::NO_CONTENT);
        std::fs::write(root.path().join("click.refuse"), "").unwrap();
        std::fs::write(root.path().join("click.foreground"), "no_effect").unwrap();
        let refused = send(&app, "POST", &at("input"), TAILNET, &[], tap.clone()).await;
        std::fs::write(root.path().join("type_text.refuse"), "no_effect").unwrap();
        let text = send(
            &app,
            "POST",
            &at("input"),
            TAILNET,
            &[],
            json!({"text":"fixture"}),
        )
        .await;
        let close_code = match replaced_close {
            Some(Ok(Message::Close(Some(frame)))) => Some(u16::from(frame.code)),
            _ => None,
        };
        assert_eq!(
            (close_code, text.status(), refused.status()),
            (Some(4003), StatusCode::CONFLICT, StatusCode::CONFLICT)
        );
        assert_eq!(json_body(text).await["error"], "input_refused");
        assert_eq!(json_body(refused).await["error"], "input_refused");
        let recovered = send(&app, "GET", &at("screen"), TAILNET, &[], Value::Null).await;
        assert_eq!(recovered.status(), StatusCode::OK);
        std::fs::write(
            root.path().join("type_text.refuse"),
            "no_focused_text_input",
        )
        .unwrap();
        let unfocused = send(
            &app,
            "POST",
            &at("input"),
            TAILNET,
            &[],
            json!({"text": "fixture"}),
        )
        .await;
        assert_eq!(unfocused.status(), StatusCode::CONFLICT);
        assert_eq!(json_body(unfocused).await["error"], "no_focused_text_input");
        for payload in [
            json!({"u": 0.0, "v": 0.0, "pid": 99}),
            json!({"text": "fixture", "window_id": 999}),
            json!({"key": "Home"}),
        ] {
            let response = send(&app, "POST", &at("input"), TAILNET, &[], payload.clone()).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{payload}");
        }
        for payload in [json!({"text": "fixture"}), json!({"key": "Return"})] {
            assert_eq!(
                send(&app, "POST", &at("input"), TAILNET, &[], payload)
                    .await
                    .status(),
                StatusCode::NO_CONTENT
            );
        }

        let done = at("done");
        let input = at("input");
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixListener;
        let pressing = UnixListener::bind(root.path().join("press_key.sock")).unwrap();
        let closing = UnixListener::bind(root.path().join("end_session.sock")).unwrap();
        let (busy, (left, right, late)) = tokio::join!(
            send(&app, "POST", &input, TAILNET, &[], json!({"key": "Return"})),
            async {
                let mut key = driver_call(&pressing).await;
                let finish = || send(&app, "POST", &done, TAILNET, &[], json!({}));
                let (left, right) = (finish(), finish());
                tokio::pin!(left, right);
                assert!(futures::poll!(&mut left).is_pending());
                assert!(futures::poll!(&mut right).is_pending());
                key.write_all(b"+").await.unwrap();
                tokio::join!(left, right, async {
                    let mut close = driver_call(&closing).await;
                    let late = send(&app, "POST", &input, TAILNET, &[], json!({"text": "late"}));
                    tokio::pin!(late);
                    assert!(futures::poll!(&mut late).is_pending());
                    close.write_all(b"+").await.unwrap();
                    late.await
                })
            }
        );
        assert_eq!(busy.status(), StatusCode::NO_CONTENT);
        assert_eq!(late.status(), StatusCode::GONE);
        let mut statuses = [left.status(), right.status()];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::OK, StatusCode::GONE]);
        let resumed = json_body(if left.status() == StatusCode::OK {
            left
        } else {
            right
        })
        .await;
        assert_eq!(
            (
                resumed["resume_status"].as_str(),
                resumed["resume_error"].as_str()
            ),
            (Some("failed"), Some("invalid_target"))
        );
        assert_eq!(active().await, 0);
        let closed = send(&app, "POST", &at("input"), TAILNET, &[], tap).await;
        assert_eq!(closed.status(), StatusCode::GONE);

        assert!(
            matches!(await_within(stream.next(),WAIT_CAP).await,Some(Ok(Message::Close(Some(frame)))) if u16::from(frame.code)==4001)
        );
        let log = std::fs::read_to_string(root.path().join("driver.log")).unwrap();
        let calls: Vec<Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let named = |tool: &str| {
            calls
                .iter()
                .filter(|call| call[0] == tool)
                .collect::<Vec<_>>()
        };
        let clicks = named("click");
        assert_eq!(clicks.len(), 3);
        assert_eq!(clicks[1][1]["delivery_mode"], "background");
        assert_eq!(clicks[2][1]["delivery_mode"], "foreground");
        assert_eq!(
            (clicks[0][1]["x"].as_u64(), clicks[0][1]["y"].as_u64()),
            (Some(32), Some(0))
        );
        assert!(
            named("type_text")
                .iter()
                .any(|call| call[1]["text"] == "fixture")
        );
        assert!(
            named("press_key")
                .iter()
                .any(|call| call[1]["key"] == "Return")
        );
        assert_eq!(named("end_session").len(), 1);
        let session = &named("end_session")[0][1]["session"];
        for call in calls.iter().filter(|call| call[0] != "end_session") {
            if call[0] != "list_windows" {
                assert_eq!(
                    (call[1]["pid"].as_u64(), call[1]["window_id"].as_u64()),
                    (Some(41), Some(93)),
                    "{call}"
                );
            }
            assert_eq!(&call[1]["session"], session, "{call}");
        }

        let expiring = issue(&app).await;
        let restarted = handoff_app(
            root.path(),
            Some(pool.clone()),
            None,
            SERVING,
            Fake::default(),
        );
        let first = send(
            &app,
            "GET",
            &format!("{expiring}/screen"),
            TAILNET,
            &[],
            Value::Null,
        )
        .await;
        assert_eq!(first.status(), StatusCode::OK);
        let mut stream = connect(&app, &expiring).await;
        assert!(matches!(
            await_within(stream.next(), WAIT_CAP).await,
            Some(Ok(Message::Binary(_)))
        ));
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(600)).await;
        tokio::time::resume();
        let expired = await_within(
            stream
                .by_ref()
                .skip_while(|message| std::future::ready(matches!(message, Ok(Message::Ping(_)))))
                .next(),
            WAIT_CAP,
        )
        .await;
        assert!(
            matches!(expired, Some(Ok(Message::Close(Some(frame)))) if u16::from(frame.code) == 4001)
        );
        for (router, link) in [(&app, &expiring), (&restarted, &expiring), (&app, &link)] {
            let response = send(
                router,
                "GET",
                &format!("{link}/screen"),
                TAILNET,
                &[],
                Value::Null,
            )
            .await;
            assert_eq!(response.status(), StatusCode::GONE);
            let message = json_body(response).await["message"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(
                message.contains("아이메시지로 \"했어\"라고 답해 주세요"),
                "{message}"
            );
        }
        assert_eq!(active().await, 0);
        crate::test_support::wait::poll_within(
            async || {
                let log = std::fs::read_to_string(root.path().join("driver.log")).unwrap();
                (log.matches("end_session").count() == 2)
                    .then_some(())
                    .ok_or(log)
            },
            WAIT_CAP,
            "expiry ends the driver",
        )
        .await
        .unwrap();
        wait_for_closed_card(&guards.1, "시간이 지나").await;
        drop((app, restarted, guards));
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn handoff_preflight_rejects_browser_without_target_obstructed_windows_and_changed_open_view_pg()
     {
        use crate::services::chat::status::queue_texts;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let _listener = crate::services::chat::pg_wakeup::listening_for_tests(&pool).await;
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            "handoff-agent",
            Some("7896451"),
            None,
        )
        .await;
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let runtime = register_inject_runtime(&registry, &[7_896_451], Some(pool.clone())).await;
        let bot = card_bot(&registry).await;
        let _rest = crate::services::chat::test_fixtures::rest_for_test(bot.http.clone());
        let _busy = crate::services::chat::status::hold_busy_channel(&runtime, 7_896_451).await;
        remote_tool(dir);
        let remote_app = handoff_app(
            dir,
            Some(pool.clone()),
            Some(registry.clone()),
            SERVING,
            Fake::mac(dir),
        );
        let local_app = handoff_app(
            dir,
            Some(pool.clone()),
            Some(registry),
            SERVING,
            Fake::default(),
        );
        let write_windows = |windows: Value| {
            std::fs::write(
                dir.join("windows.json"),
                json!({"windows": windows}).to_string(),
            )
            .unwrap();
        };
        let safari_target = || {
            json!({
                "pid": 41, "window_id": 93, "title": "Checkout",
                "bundle_id": "com.apple.Safari",
                "bounds": {"x": 4, "y": 8, "width": 500, "height": 300},
                "is_on_screen": true, "layer": 0, "z_index": 10
            })
        };
        let plain_target = |on_screen: bool| {
            json!({
                "pid": 41, "window_id": 93, "title": "Workspace",
                "bounds": {"x": 4, "y": 8, "width": 500, "height": 300},
                "is_on_screen": on_screen, "layer": 0, "z_index": 10
            })
        };

        write_windows(json!([safari_target()]));
        for app in [&remote_app, &local_app] {
            let refused = post_card(app, card_request(false)).await;
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
            let body = json_body(refused).await;
            assert_eq!(body["error"], "handoff_browser_target_required");
            let message = body["message"].as_str().unwrap();
            assert!(
                message.contains("--expect-text") && message.contains("--ego-space"),
                "{message}"
            );
        }
        assert!(bot.every_write().is_empty());

        for (case, windows, expected_msg, forbidden) in [
            (
                "offscreen",
                json!([plain_target(false)]),
                "화면에 보이지 않아요",
                None,
            ),
            (
                "same-app-modal",
                json!([
                    plain_target(true),
                    {
                        "pid": 41, "window_id": 95, "title": "패스키 확인",
                        "kind": "modal", "layer": 8, "is_on_screen": true,
                        "bounds": {"x": 60, "y": 60, "width": 320, "height": 200}
                    }
                ]),
                "95번",
                None,
            ),
            (
                "same-app-window",
                json!([
                    plain_target(true),
                    {
                        "pid": 41, "window_id": 96, "title": "설정",
                        "layer": 0, "z_index": 20, "is_on_screen": true,
                        "bounds": {"x": 100, "y": 100, "width": 400, "height": 300}
                    }
                ]),
                "96번",
                None,
            ),
            (
                "other-app-window",
                json!([
                    plain_target(true),
                    {
                        "pid": 99, "window_id": 120, "title": "SECRET_PRIVATE_MAIL",
                        "layer": 0, "z_index": 20, "is_on_screen": true,
                        "bounds": {"x": 100, "y": 100, "width": 400, "height": 300}
                    }
                ]),
                "다른 앱의 창이 대상 창을 가리고 있어요",
                Some("SECRET_PRIVATE_MAIL"),
            ),
        ] {
            write_windows(windows);
            for app in [&remote_app, &local_app] {
                let refused = post_card(app, card_request(false)).await;
                assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE, "{case}");
                let body = json_body(refused).await;
                assert_eq!(body["error"], "screen_failed", "{case}: {body}");
                let message = body["message"].as_str().unwrap();
                assert!(message.contains(expected_msg), "{case}: {message}");
                if let Some(secret) = forbidden {
                    assert!(!body.to_string().contains(secret), "{case}: {body}");
                }
            }
        }
        assert!(bot.every_write().is_empty());

        let clean_safari_windows = || {
            json!([
                safari_target(),
                {
                    "pid": 41, "window_id": 97, "title": "Sharing",
                    "kind": "window_sharing_indicator", "layer": 8, "z_index": 50,
                    "is_on_screen": true, "bounds": {"x": 4, "y": 8, "width": 200, "height": 40}
                },
                {
                    "pid": 41, "window_id": 98, "title": "Toast",
                    "kind": "passive_popup", "layer": 0, "z_index": 40,
                    "is_on_screen": true, "bounds": {"x": 4, "y": 8, "width": 200, "height": 40}
                },
                {
                    "pid": 99, "window_id": 121, "title": "Side App",
                    "layer": 0, "z_index": 30, "is_on_screen": true,
                    "bounds": {"x": 700, "y": 8, "width": 400, "height": 300}
                }
            ])
        };
        write_windows(clean_safari_windows());
        std::fs::write(
            dir.join("page"),
            json!({"observations": [{"role": "AXStaticText", "value": "결제 승인 요청"}]})
                .to_string(),
        )
        .unwrap();
        let mut safari_req = card_request(false);
        safari_req["expect_text"] = json!("결제 승인");
        let created = post_card(&remote_app, safari_req).await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let id = json_body(created).await["close_id"]
            .as_str()
            .unwrap()
            .to_owned();

        let mut blocked_open = clean_safari_windows();
        blocked_open.as_array_mut().unwrap().push(json!({
            "pid": 99, "window_id": 122, "title": "SECRET_OPEN_CHAT",
            "layer": 0, "z_index": 60, "is_on_screen": true,
            "bounds": {"x": 20, "y": 20, "width": 300, "height": 200}
        }));
        write_windows(blocked_open);
        let (status, body) = open_card(&remote_app, &id).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"], "screen_failed");
        assert_eq!(body["agent_notified"], true);
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .contains("다른 앱의 창이 대상 창을 가리고 있어요")
        );
        assert!(!body.to_string().contains("SECRET_OPEN_CHAT"));
        let notified = queue_texts(&runtime, 7_896_451).await;
        assert_eq!(notified.len(), 1);
        assert!(!notified[0].contains("SECRET_OPEN_CHAT"));

        write_windows(clean_safari_windows());
        std::fs::write(
            dir.join("page"),
            json!({"observations": [{"role": "AXStaticText", "value": "개인 메일"}]}).to_string(),
        )
        .unwrap();
        let (status, body) = open_card(&remote_app, &id).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"], "screen_failed");
        assert_eq!(body["agent_notified"], true);
        assert!(body["message"].as_str().unwrap().contains("찾지 못했어요"));
        assert!(!body.to_string().contains("개인 메일"));
        assert_eq!(queue_texts(&runtime, 7_896_451).await.len(), 2);

        std::fs::write(
            dir.join("page"),
            json!({"observations": [{"role": "AXStaticText", "value": "결제 승인 요청"}]})
                .to_string(),
        )
        .unwrap();
        let (status, opened) = open_card(&remote_app, &id).await;
        assert_eq!(status, StatusCode::OK, "{opened}");
        assert_eq!(
            opened,
            json!({"url": "https://node-a.tail1234.ts.net:7443/display/virtual", "shared": false})
        );

        drop((remote_app, local_app, _busy, _listener));
        pool.close().await;
        db.drop().await;
    }
}

mod dashboard_response_types {
    use std::collections::BTreeMap;
    use std::path::Path;
    use ts_rs::{Config, TS, TypeVisitor};

    use super::super::{
        agents_crud, campaigns::dashboard_response as campaigns, health_api, release_notes,
        routines::handlers,
    };
    use crate::services::{
        dispatched_sessions::DispatchedSessionListResponse,
        routines::execution_mode::ExecutionProjection,
    };

    struct Bindings {
        config: Config,
        responses: Vec<String>,
        types: BTreeMap<String, String>,
    }

    impl TypeVisitor for Bindings {
        fn visit<T: TS + 'static + ?Sized>(&mut self) {
            if T::output_path().is_none() {
                return;
            }
            let name = T::ident(&self.config);
            let declaration = T::decl(&self.config);
            if let Some(previous) = self.types.insert(name, declaration.clone()) {
                assert_eq!(previous, declaration);
            } else {
                T::visit_dependencies(self);
            }
        }
    }

    impl Bindings {
        fn response<T: TS + 'static>(&mut self) {
            self.visit::<T>();
            self.responses.push(T::ident(&self.config));
        }

        fn optional_flatten<T: TS + 'static, U: TS + 'static>(&mut self) {
            self.visit::<U>();
            let declaration = self.types.get_mut(&T::ident(&self.config)).unwrap();
            *declaration = format!(
                "{} & Partial<{}>;",
                declaration.trim_end_matches(';'),
                U::ident(&self.config)
            );
        }
    }

    #[test]
    fn dashboard_response_types_match_rust() {
        use agents_crud::dashboard_response::{AgentListResponse, SessionListResponse};
        let mut bindings = Bindings {
            responses: Vec::new(),
            config: Config::default().with_large_int("number"),
            types: BTreeMap::new(),
        };
        bindings.response::<super::super::onboarding::JoinInstructions>();
        bindings.response::<crate::services::onboarding::OnboardingConnectionStatus>();
        bindings.response::<super::super::auth::DashboardSession>();
        bindings.response::<super::super::auth::DashboardSocketTicket>();
        bindings.response::<crate::services::settings::SettingsDocument>();
        bindings.response::<crate::services::settings::SettingsOkResponse>();
        bindings.response::<crate::services::settings::SettingsConfigEntriesResponse>();
        bindings.response::<crate::services::settings::SettingsConfigPatchResponse>();
        bindings.response::<crate::services::settings::RuntimeConfigResponse>();
        bindings.response::<crate::services::operator_connectors::OptionalConnectorsResponse>();
        bindings.response::<crate::db::prompt_manifests::PromptManifestStorageStats>();
        bindings.visit::<crate::services::chat::status::DiscordHealthSnapshot>();
        bindings.response::<super::super::skills_api::SkillCatalogResponse>();
        bindings.response::<super::super::skills_api::SkillRankingResponse>();
        bindings.response::<crate::services::agents::serialization::AgentSkillsResponse>();
        bindings.response::<AgentListResponse>();
        bindings.response::<agents_crud::AgentResponse>();
        bindings.response::<agents_crud::AgentUpdateResponse>();
        bindings.response::<agents_crud::AgentDeleteResponse>();
        bindings.response::<super::super::agents_setup::AgentSetupResponse>();
        bindings.response::<agents_crud::AgentDuplicateResponse>();
        bindings.response::<SessionListResponse>();
        bindings.response::<DispatchedSessionListResponse>();
        bindings.response::<crate::db::campaigns::issue_sync::CampaignListResponse>();
        bindings.response::<crate::db::campaigns::issue_sync::CampaignDetailResponse<'static>>();
        bindings.response::<health_api::dashboard_response::PublicHealthResponse>();
        bindings.response::<handlers::RoutineListResponse>();
        bindings.response::<handlers::RoutineRunsResponse>();
        bindings.response::<crate::services::routines::RoutineRunArchive>();
        bindings.response::<handlers::RoutineLifecycleResult>();
        bindings.response::<release_notes::ReleaseNoteList>();
        bindings.response::<release_notes::ReleaseNote>();
        bindings
            .response::<crate::services::agents::serialization::AgentDispatchedSessionsResponse>();
        bindings.response::<super::super::discord::DiscordBindingsResponse>();
        bindings.response::<super::super::discord::DiscordChannelInfo>();
        bindings.response::<super::super::stats::DashboardStats>();
        bindings.response::<super::super::telemetry_latency::LatencyRangeResponse>();
        bindings.response::<super::super::agent_telemetry::AgentTimeSplitResponse>();
        bindings.response::<super::super::agent_telemetry::ToolActivityResponse>();
        bindings.response::<crate::services::dispatched_sessions::ForceKillResponse>();
        bindings.response::<super::super::provider_auth_profiles::ProviderLoginStartResponse>();
        bindings.response::<super::super::provider_auth_profiles::ProviderLoginCompleteResponse>();
        bindings.response::<super::super::provider_auth_profiles::ProviderProfileRemovedResponse>();
        bindings.response::<super::super::provider_auth_profiles::ProviderPrimaryProfileResponse>();
        bindings.response::<crate::services::onboarding::OnboardingValidateTokenResponse>();
        bindings.response::<crate::services::onboarding::OnboardingProviderCheckResponse>();
        bindings.response::<crate::services::onboarding::OnboardingChannelsResponse>();
        bindings.response::<crate::services::onboarding::OnboardingPromptResponse>();
        bindings.response::<crate::services::onboarding::OnboardingCompleteResponse>();
        bindings.response::<crate::services::onboarding::OnboardingDraftResponse>();
        bindings.response::<crate::services::onboarding::OnboardingDraftSavedResponse>();
        bindings.response::<crate::services::onboarding::OnboardingDraftDeletedResponse>();
        bindings.response::<crate::services::onboarding::engine::OnboardingEnginesResponse>();
        bindings.response::<crate::services::onboarding::engine::OnboardingEngineInstallResponse>();
        bindings.response::<crate::services::onboarding::memory::OnboardingMemoryResponse>();
        bindings.response::<crate::receipt::ReceiptData>();
        bindings.response::<crate::receipt::TokenAnalyticsData>();
        bindings.response::<super::super::provider_auth_profiles::ProviderAuthProfilesResponse>();
        bindings.response::<super::super::provider_cli_api::ProviderCliStatusResponse>();
        bindings.response::<super::super::prompt_audit::projection::PromptResponse>();
        bindings.response::<super::super::prompt_audit::anchors::AnchorResponse>();
        bindings.response::<crate::services::agents::serialization::AgentTranscriptsResponse>();
        bindings.response::<adk_runtime::services::transcript_view::TranscriptView>();
        bindings.response::<adk_runtime::services::transcript_view::TranscriptSearchPage>();
        bindings.visit::<crate::db::session_transcripts::SessionTranscriptEvent>();
        bindings.response::<crate::services::agents::serialization::AgentTimelineResponse>();
        bindings.response::<super::super::agents::AgentTurnResponse>();
        bindings.response::<super::super::agents::AgentTurnStopResponse>();
        bindings.response::<crate::services::analytics::AuditLogsResponse>();
        bindings.response::<crate::services::analytics::RateLimitsResponse>();
        bindings.response::<super::super::execution_requirements::AgentExecutionNodeResponse>();
        bindings.response::<crate::services::cluster::agent_execution_node::AgentExecutionNode>();
        bindings.response::<campaigns::CampaignWriteResponse>();
        bindings.response::<campaigns::CampaignDeleteResponse>();
        bindings.visit::<crate::db::projects::runs::ItemView>();
        bindings.response::<super::super::projects::ProjectWorkspacesResponse>();
        bindings.response::<super::super::projects::ProjectListResponse>();
        bindings.response::<super::super::projects::ProjectResponse>();
        bindings.response::<super::super::projects::ProjectStopResponse>();
        bindings.response::<super::super::projects::items::ProjectItemListResponse>();
        bindings.response::<super::super::projects::items::ProjectItemResponse>();
        bindings.response::<super::super::projects::items::ProjectItemMoveResponse>();
        bindings.response::<super::super::projects::items::ProjectItemActionResponse>();
        bindings.response::<super::super::projects::items::ProjectRunResponse>();
        bindings.response::<super::super::projects::runs::ProjectTimelineResponse>();
        bindings.response::<super::super::projects::runs::ProjectRunsResponse>();
        bindings.response::<super::super::projects::runs::ProjectRunDetailResponse>();
        bindings.response::<super::super::projects::runs::ProjectRunSubmitResponse>();
        bindings.response::<super::super::projects::runs::ProjectRunResourceResponse>();
        bindings.response::<super::super::projects::runs::ProjectEvalBatchResponse>();
        bindings.response::<super::super::projects::artifacts::ProjectArtifactResponse>();
        bindings.response::<crate::db::projects::evals::ProjectEvalReportResponse>();
        bindings.response::<super::super::projects::PipelineResponse>();
        bindings.response::<super::super::projects::PipelineRevisionsResponse>();
        bindings.response::<crate::db::projects::pipelines::Saved>();
        bindings.response::<super::super::decision_inbox::DecisionPageResponse>();
        bindings.response::<super::super::decision_inbox::DecisionDetailResponse>();
        bindings.response::<super::super::decision_inbox::DecisionSelectionResponse>();
        bindings.response::<super::super::decision_inbox::DecisionOpinionResponse>();
        bindings.response::<super::super::user_session::UserSessionResponse<'static>>();
        bindings.response::<super::super::user_session::PairingResponse>();
        bindings.response::<super::super::user_session::SessionRevokedResponse>();
        bindings.response::<super::super::calendar::CalendarEntryPage>();
        bindings.response::<super::super::calendar::CalendarEntryResponse>();
        bindings.response::<super::super::calendar::CalendarEntryDeleted>();
        bindings.response::<super::super::my_tasks::MyTaskPage>();
        bindings.response::<super::super::my_tasks::MyTaskResponse>();
        bindings.response::<super::super::users::UserListResponse>();
        bindings.response::<super::super::users::UserResponse>();
        bindings
            .optional_flatten::<crate::services::routines::RoutineListItem, ExecutionProjection>();
        let docs = regex::Regex::new(r"(?s)\n/\*\*.*?\*/\s*").unwrap();
        let mut generated: String = bindings
            .types
            .values()
            .map(|decl| format!("export {}\n", docs.replace_all(decl, "")))
            .collect();
        let omitted = super::super::campaigns::SUMMARY_OMITTED_NODE_FIELDS
            .map(|field| format!("{field:?}"))
            .join(" | ");
        generated.push_str(&format!("export type SummaryOmissions = {omitted};\n"));
        generated.push_str("export type CampaignSummaryNode = Omit<Node, SummaryOmissions> & Partial<Pick<Node, SummaryOmissions>>;\n");
        generated.push_str("export type CampaignSummaryList = Omit<CampaignListResponse, 'campaigns'> & { campaigns: Array<Omit<Campaign, 'nodes'> & { nodes: CampaignSummaryNode[], nodes_partial: true }> };\n");
        generated.push_str("export type DashboardHealthDetail = Pick<PublicHealthResponse, 'db' | 'dashboard' | 'startup_degraded_reasons'> & Pick<DiscordHealthSnapshot, 'status' | 'version' | 'deferred_hooks' | 'queue_depth' | 'recovery_duration' | 'degraded_reasons'> & Partial<Pick<DiscordHealthSnapshot, 'uptime_secs' | 'global_active' | 'global_finalizing' | 'providers'>>;\n");
        bindings
            .responses
            .extend(["CampaignSummaryList".into(), "DashboardHealthDetail".into()]);
        generated.push_str("\nexport interface DashboardResponses {\n");
        for name in bindings.responses {
            generated.push_str(&format!("  {name}: {name};\n"));
        }
        generated.push_str("}\n");
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("dashboard/src/api/generated/dashboardResponses.ts");
        if std::env::var_os("WRITE_DASHBOARD_TYPES").is_some() {
            std::fs::write(path, generated).unwrap();
        } else {
            assert!(
                std::fs::read_to_string(path).is_ok_and(|file| file == generated),
                "Run WRITE_DASHBOARD_TYPES=1 cargo nextest run -p agentdesk --lib dashboard_response_types_match_rust"
            );
        }
    }
}
