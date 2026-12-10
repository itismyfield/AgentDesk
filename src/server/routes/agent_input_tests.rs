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
    config.policies.dir = root.join("policies");
    config.policies.hot_reload = false;
    config.data.dir = root.join("data");
    std::fs::create_dir_all(&config.policies.dir).unwrap();
    AppState {
        engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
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
        "", ".", "..", "../bad", "a/b", "a\\b", "a.b", "a b", "한글", "a\0b",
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
        assert_eq!(response.status(), StatusCode::OK, "get {id}");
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
    _env: crate::config::TestEnvVarGuard,
    db: crate::dispatch::test_support::DispatchPostgresTestDb,
    state: AppState,
    prompt: std::path::PathBuf,
    vault: std::path::PathBuf,
}

#[cfg(unix)]
impl ManagedPromptFixture {
    async fn new(department: Option<&str>) -> Self {
        let parent = tempfile::tempdir().unwrap();
        let runtime = parent.path().join("runtime");
        let vault = parent.path().join("vault/x.prompt.md");
        let prompt = runtime.join("config/agents/x.prompt.md");
        std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
        std::fs::create_dir_all(prompt.parent().unwrap()).unwrap();
        std::fs::write(&vault, "vault prompt 한글").unwrap();
        std::os::unix::fs::symlink(&vault, &prompt).unwrap();
        let env = crate::config::test_env::set_agentdesk_root_for_test(&runtime);
        let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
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
            _env: env,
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

#[cfg(unix)]
#[tokio::test]
async fn agent_crud_ignores_retired_department_writes_pg() {
    let fixture = ManagedPromptFixture::new(Some("legacy-department")).await;
    let state = &fixture.state;
    let create = serde_json::from_value(json!({
        "id": "new-agent", "name": "New Agent", "name_ko": "신규", "provider": "codex",
        "department": "create-department", "avatar_emoji": "🌱",
        "discord_channel_id": "201", "discord_channel_cdx": "202"
    }))
    .unwrap();
    let (status, Json(created)) = agents_crud::create_agent(State(state.clone()), Json(create))
        .await
        .unwrap();
    assert_eq!(status, StatusCode::CREATED);
    let created = &created["agent"];
    assert_eq!(created["name"], "New Agent");
    assert_eq!(created["name_ko"], "신규");
    assert_eq!(created["provider"], "codex");
    assert_eq!(created["avatar_emoji"], "🌱");
    assert_eq!(created["discord_channel_cc"], "201");
    assert_eq!(created["discord_channel_alt"], "202");

    let update = serde_json::from_value(json!({
        "name": "Updated Source", "name_ko": "원본", "department_id": "update-department",
        "avatar_emoji": "🦊", "discord_channel_cc": "101", "promptContent": "Updated prompt 한글"
    }))
    .unwrap();
    let (status, Json(updated)) =
        agents_crud::update_agent(State(state.clone()), Path("x".into()), Json(update))
            .await
            .unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["agent"]["name"], "Updated Source");
    assert_eq!(updated["agent"]["discord_channel_id"], "101");
    assert_eq!(updated["prompt"]["changed"], true);

    for (id, channel, department) in [
        ("copy-alias", "303", Some("duplicate-department")),
        ("copy-inherited", "304", None),
    ] {
        let mut request = json!({ "new_agent_id": id, "channel_id": channel });
        if let Some(department) = department {
            request["departmentId"] = json!(department);
        }
        let request = serde_json::from_value(request).unwrap();
        let (status, Json(duplicated)) =
            agents_crud::duplicate_agent(State(state.clone()), Path("x".into()), Json(request))
                .await
                .unwrap();
        assert_eq!(status, StatusCode::CREATED, "{duplicated}");
        let agent = &duplicated["agent"];
        assert_eq!(agent["name"], "Updated Source");
        assert_eq!(agent["name_ko"], "원본");
        assert_eq!(agent["provider"], "claude");
        assert_eq!(agent["avatar_emoji"], "🦊");
        assert_eq!(agent["discord_channel_cc"], channel);
    }

    let departments = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT id, department FROM agents ORDER BY id",
    )
    .fetch_all(state.pg_pool_ref().unwrap())
    .await
    .unwrap();
    assert_eq!(
        departments,
        [
            ("copy-alias".to_string(), None),
            ("copy-inherited".to_string(), None),
            ("new-agent".to_string(), None),
            ("x".to_string(), Some("legacy-department".to_string())),
        ],
        "persisted agent departments",
    );

    let runtime = fixture.parent.path().join("runtime");
    let yaml = std::fs::read(crate::runtime_layout::config_file_path(&runtime)).unwrap();
    let config: Config = serde_yaml::from_slice(&yaml).unwrap();
    let document: serde_yaml::Value = serde_yaml::from_slice(&yaml).unwrap();
    let agents = document["agents"].as_sequence().unwrap();
    for (id, channel) in [("copy-alias", "303"), ("copy-inherited", "304")] {
        let copy_yaml = agents
            .iter()
            .find(|agent| agent["id"].as_str() == Some(id))
            .unwrap();
        assert!(
            copy_yaml.get("department").is_none(),
            "{id} YAML contains a department key"
        );
        let copy = config.agents.iter().find(|agent| agent.id == id).unwrap();
        assert_eq!(copy.name, "Updated Source");
        assert_eq!(copy.name_ko.as_deref(), Some("원본"));
        assert_eq!(copy.provider, "claude");
        assert_eq!(copy.avatar_emoji.as_deref(), Some("🦊"));
        let binding = copy.channels.get("claude").unwrap();
        assert_eq!(binding.channel_id().as_deref(), Some(channel));
        let prompt = fixture
            .prompt
            .parent()
            .unwrap()
            .join(id)
            .join("IDENTITY.md");
        assert_eq!(binding.prompt_file().as_deref(), prompt.to_str());
        assert_eq!(
            std::fs::read_to_string(prompt).unwrap(),
            "Updated prompt 한글"
        );
    }
    let source = config.agents.iter().find(|agent| agent.id == "x").unwrap();
    assert_eq!(source.department.as_deref(), Some("legacy-department"));
    fixture.finish().await;
}

#[tokio::test]
async fn legacy_agent_rows_support_get_update_delete_without_prompt_paths_pg() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::test_env::set_agentdesk_root_for_test(root.path());
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "legacy_agent",
        "legacy agent CRUD",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let mut state = state(root.path());
    state.pg_pool = Some(pool.clone());
    for id in ["legacy.agent", "요리사", "../legacy"] {
        sqlx::query("INSERT INTO agents (id, name, provider) VALUES ($1, 'Legacy', 'claude')")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        let (status, Json(agent)) = agents_crud::get_agent(State(state.clone()), Path(id.into()))
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(agent["agent"]["id"], id);
        assert!(agent["agent"]["prompt_path"].is_null());
        assert!(agent["agent"]["prompt_content"].is_null());
        let body = serde_json::from_value(serde_json::json!({"name": "Updated"})).unwrap();
        let (status, Json(agent)) =
            agents_crud::update_agent(State(state.clone()), Path(id.into()), Json(body))
                .await
                .unwrap();
        assert_eq!(status, StatusCode::OK);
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
        engine: crate::ke_engine_test_host::policy_engine(&config).unwrap(),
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
    assert_eq!(body["model"], "gemini-decision-1");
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
    // Each case gets its own installed gate, just as on server startup.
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
