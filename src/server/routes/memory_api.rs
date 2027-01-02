use crate::domain::ids::ChannelId;
use crate::domain::memory::MemoryBackendKind;
use crate::domain::tool_summary::redact_token_prefixes;
use crate::domain::tool_text::redact_bearer_tokens;
use crate::services::channel_roles::config_projection::channel_name;
use crate::services::channel_roles::{SettingsChannel, resolve_role_binding, resolve_workspace};
use crate::services::memory::{MementoBackend, MementoRuntimeConfig, resolve_memento_agent_id};
use crate::utils::redact::redact_known_secrets;
use std::time::Duration;

use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row};

use super::AppState;
use super::respond::{Reply, error, ok, trimmed_nonempty};
use crate::error::{AppError, AppResult};
use crate::services::memory::MementoRememberRequest;

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum MemoryBackend {
        Memento => "memento",
        Local => "local",
    }
    fn as_str(self) -> &'static str
);

fn configured_memento() -> Option<crate::services::memory::ExternalMemoryBackendState> {
    if crate::utils::env_flag("ADK_FORCE_LOCAL_MEMORY", false) {
        return None;
    }
    crate::services::memory::backend_state(MemoryBackendKind::Memento)
        .filter(|state| state.configured)
}

pub(crate) fn detect_memory_backend() -> MemoryBackend {
    if configured_memento().is_some_and(|state| state.active) {
        MemoryBackend::Memento
    } else {
        MemoryBackend::Local
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct RecallBody {
    #[serde(alias = "agent")]
    pub agent_id: Option<String>,
    pub keywords: Option<Vec<String>>,
    pub text: Option<String>,
    pub workspace: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct RememberBody {
    #[serde(rename = "agentId")]
    pub agent_id: Option<String>,
    pub content: String,
    pub topic: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub importance: Option<f64>,
    pub workspace: Option<String>,
    pub global: Option<bool>,
    pub channel_id: Option<u64>,
    pub channel_name: Option<String>,
    pub keywords: Option<Vec<String>>,
}

pub async fn memory_recall(
    State(state): State<AppState>,
    Json(body): Json<RecallBody>,
) -> AppResult<Reply> {
    if body
        .agent_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty())
    {
        return Ok(error(StatusCode::BAD_REQUEST, "agent_id is required"));
    }
    let backend = detect_memory_backend();

    if backend == MemoryBackend::Memento {
        return Ok(memento_recall(&state, body).await);
    }
    if body.agent_id.is_some() {
        return Ok(super::respond::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "memento unavailable",
        ));
    }

    let fragments = local_recall_pg(&state, &body)
        .await
        .map_err(|error| AppError::database(format!("local recall failed: {error}")))?;

    Ok(ok(json!({
        "fragments": fragments,
        "source": MemoryBackend::Local.as_str(),
        "detected_backend": backend.as_str(),
    })))
}

pub async fn memory_remember(
    State(state): State<AppState>,
    Json(body): Json<RememberBody>,
) -> AppResult<Reply> {
    for (value, error) in [
        (&body.content, "content is required"),
        (&body.topic, "topic is required"),
        (&body.kind, "type is required"),
    ] {
        if value.trim().is_empty() {
            return Err(AppError::bad_request(error));
        }
    }

    if let Some(memento) = configured_memento() {
        if let Some(error) = validate_memento_remember_scope(&body) {
            return Err(AppError::bad_request(error));
        }
        if !memento.active || memento_remember(&body).await.is_err() {
            tracing::warn!(target: "memory_api", "memento remember failed");
            return Ok(error(
                StatusCode::SERVICE_UNAVAILABLE,
                "memento remember unavailable",
            ));
        }
        return Ok(ok(json!({
            "id": format!("memento:{}", body.topic.trim()),
            "source": MemoryBackend::Memento.as_str(),
        })));
    }

    let id = local_remember_pg(&state, &body)
        .await
        .map_err(|error| AppError::database(format!("local remember failed: {error}")))?;
    Ok(ok(json!({
        "id": id,
        "source": MemoryBackend::Local.as_str(),
        "detected_backend": MemoryBackend::Local.as_str(),
    })))
}

fn validate_memento_remember_scope(body: &RememberBody) -> Option<String> {
    if body.agent_id.as_deref().is_some_and(|id| id != "default") {
        return Some(
            "agentId must be default for shared writes or omitted for private writes".into(),
        );
    }
    let global = body.global.unwrap_or(false);
    let workspace = trimmed_nonempty(body.workspace.as_deref());
    if global && workspace.is_some() {
        return Some("global=true cannot be combined with workspace".to_string());
    }
    if matches!(body.channel_id, Some(0)) {
        return Some("channel_id must be a non-zero Discord snowflake".to_string());
    }
    let has_workspace_override = std::env::var("MEMENTO_WORKSPACE")
        .ok()
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);
    if !global && workspace.is_none() && body.channel_id.is_none() && !has_workspace_override {
        return Some(
            "Memento remember requires workspace, channel_id, global=true, or MEMENTO_WORKSPACE"
                .to_string(),
        );
    }
    None
}

async fn memento_recall(state: &AppState, body: RecallBody) -> Reply {
    let Some(agent) = trimmed_nonempty(body.agent_id.as_deref()) else {
        return error(StatusCode::BAD_REQUEST, "agent_id is required");
    };
    let request = async {
        let pool = state.pg_pool_ref().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let channel = crate::db::agents::load_agent_channel_bindings_pg(pool, agent)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .and_then(|binding| binding.primary_channel())
            .and_then(|raw| crate::config::channel_snowflake(&raw))
            .map(ChannelId::new)
            .ok_or(StatusCode::NOT_FOUND)?;
        let settings = SettingsChannel::of(channel, channel_name(channel.get()).as_deref());
        let role = resolve_role_binding(&settings)
            .filter(|role| role.role_id == agent)
            .ok_or(StatusCode::NOT_FOUND)?;
        if role.memory.backend != MemoryBackendKind::Memento {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let (source, name) = settings.key();
        let path = resolve_workspace(source, name);
        let config = MementoRuntimeConfig::load().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let backend = MementoBackend::new(role.memory);
        let workspace = backend
            .session_workspace(&config, path.as_deref(), &role.role_id, source.get())
            .await;
        let agent_id = resolve_memento_agent_id(&role.role_id, source.get());
        let limit = body.limit.unwrap_or(20).clamp(1, 200);
        let mut args = json!({"workspace":workspace,"agentId":agent_id,"pageSize":limit,"tokenBudget":8000,
                "excludeSeen":false});
        let keywords: Vec<_> = body
            .keywords
            .iter()
            .flatten()
            .filter_map(|k| trimmed_nonempty(Some(k)))
            .collect();
        if !keywords.is_empty() {
            args["keywords"] = json!(keywords);
        }
        if let Some(text) = trimmed_nonempty(body.text.as_deref()) {
            args["text"] = json!(text);
        }
        let result = backend
            .call_tool(&config, "recall", args)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let rows = result.payload["fragments"]
            .as_array()
            .ok_or(StatusCode::BAD_GATEWAY)?;
        rows.iter()
            .take(limit as usize)
            .map(recall_fragment)
            .collect::<Result<Vec<_>, _>>()
    };
    match tokio::time::timeout(Duration::from_secs(3), request).await {
        Err(_) => error(StatusCode::GATEWAY_TIMEOUT, "memento recall timed out"),
        Ok(Err(StatusCode::NOT_FOUND)) => {
            error(StatusCode::NOT_FOUND, "agent channel binding not found")
        }
        Ok(Err(status)) => error(status, "memento recall unavailable"),
        Ok(Ok(fragments)) => {
            ok(json!({"source":"memento","detected_backend":"memento","fragments":fragments}))
        }
    }
}

fn recall_fragment(row: &Value) -> Result<Value, StatusCode> {
    let redact =
        |value: &str| redact_token_prefixes(&redact_bearer_tokens(&redact_known_secrets(value)));
    let text = |key: &str| row[key].as_str().map(redact);
    let content = text("content").ok_or(StatusCode::BAD_GATEWAY)?;
    let keywords: Vec<_> = row["keywords"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(redact)
        .collect();
    Ok(json!({
        "id":text("id").unwrap_or_default(),
        "content":content,
        "topic":text("topic").unwrap_or_default(),
        "type":text("type").unwrap_or_default(),
        "importance":row["importance"].as_f64(),
        "workspace":text("workspace"),
        "keywords":keywords,
        "created_at":text("createdAt").or_else(||text("created_at")),
    }))
}

async fn local_recall_pg(state: &AppState, body: &RecallBody) -> Result<Vec<Value>, String> {
    let pool = local_pool(state)?;
    let limit = body.limit.map(|value| value.clamp(1, 200)).unwrap_or(20) as i64;
    let mut query = QueryBuilder::new(
        "SELECT id, content, topic, kind, importance, workspace, keywords::TEXT AS keywords, created_at::TEXT AS created_at
           FROM local_memory WHERE 1=1",
    );

    if let Some(ws) = trimmed_nonempty(body.workspace.as_deref()) {
        query.push(" AND workspace = ").push_bind(ws);
    }

    let terms = body
        .keywords
        .iter()
        .flatten()
        .map(String::as_str)
        .chain(body.text.as_deref())
        .filter_map(|value| trimmed_nonempty(Some(value)));
    for term in terms {
        let like = format!("%{term}%");
        query
            .push(" AND (content ILIKE ")
            .push_bind(like.clone())
            .push(" OR topic ILIKE ")
            .push_bind(like.clone())
            .push(" OR COALESCE(keywords::TEXT, '') ILIKE ")
            .push_bind(like)
            .push(")");
    }

    query
        .push(" ORDER BY created_at DESC LIMIT ")
        .push_bind(limit);

    let rows = query
        .build()
        .fetch_all(pool)
        .await
        .map_err(|error| format!("query recall: {error}"))?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let keywords = row.try_get::<Option<String>, _>("keywords").ok().flatten();
            let keywords_value = keywords
                .as_deref()
                .filter(|s| !s.is_empty())
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or_else(|| json!([]));
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "content": row.try_get::<String, _>("content").unwrap_or_default(),
                "topic": row.try_get::<String, _>("topic").unwrap_or_default(),
                "type": row.try_get::<String, _>("kind").unwrap_or_default(),
                "importance": row.try_get::<Option<f64>, _>("importance").ok().flatten(),
                "workspace": row.try_get::<Option<String>, _>("workspace").ok().flatten(),
                "keywords": keywords_value,
                "created_at": row.try_get::<Option<String>, _>("created_at").ok().flatten(),
            })
        })
        .collect())
}

async fn local_remember_pg(state: &AppState, body: &RememberBody) -> Result<String, String> {
    let pool = local_pool(state)?;
    let id = format!("mem-{}", uuid::Uuid::new_v4());

    let keywords_json = body
        .keywords
        .as_ref()
        .map(|kws| {
            let cleaned: Vec<String> = kws
                .iter()
                .filter_map(|kw| trimmed_nonempty(Some(kw)).map(str::to_string))
                .collect();
            serde_json::to_string(&cleaned).unwrap_or_else(|_| "[]".to_string())
        })
        .filter(|s| s != "[]");

    sqlx::query(
        "INSERT INTO local_memory (id, content, topic, kind, importance, workspace, keywords)
         VALUES ($1, $2, $3, $4, $5, $6, $7::JSONB)",
    )
    .bind(&id)
    .bind(body.content.trim())
    .bind(body.topic.trim())
    .bind(body.kind.trim())
    .bind(body.importance)
    .bind(body.workspace.as_ref().map(|v| v.trim().to_string()))
    .bind(keywords_json)
    .execute(pool)
    .await
    .map_err(|error| format!("insert local_memory: {error}"))?;

    Ok(id)
}

fn local_pool(state: &AppState) -> Result<&sqlx::PgPool, String> {
    state
        .pg_pool_ref()
        .ok_or_else(|| "postgres pool unavailable".to_string())
}

async fn memento_remember(body: &RememberBody) -> Result<(), String> {
    let base = crate::services::channel_roles::memory_settings_for_binding(None);
    let settings = crate::domain::memory::ResolvedMemorySettings {
        backend: crate::domain::memory::MemoryBackendKind::Memento,
        ..base
    };
    let memento = crate::services::memory::MementoBackend::new(settings);

    let request = MementoRememberRequest {
        agent_id: body.agent_id.clone(),
        content: body.content.trim().to_string(),
        topic: body.topic.trim().to_string(),
        kind: body.kind.trim().to_string(),
        importance: body.importance,
        keywords: body.keywords.clone().unwrap_or_default(),
        workspace: trimmed_nonempty(body.workspace.as_deref()).map(str::to_string),
        global: body.global.unwrap_or(false),
        channel_id: body.channel_id,
        channel_name: trimmed_nonempty(body.channel_name.as_deref()).map(str::to_string),
        ..MementoRememberRequest::default()
    };

    memento.remember(request).await.map(|_| ())
}

#[cfg(test)]
mod request_body_tests {
    use super::*;

    const PG_TEST_LABEL: &str = "memory API local fallback migration test";
    const TEST_MEMENTO_ACCESS_KEY_ENV: &str = "ADK_TEST_MEMENTO_ACCESS_KEY_3743";

    struct TestEnvGuard {
        _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl TestEnvGuard {
        fn new(names: &[&'static str]) -> Self {
            let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
            let saved = names
                .iter()
                .map(|name| (*name, std::env::var_os(name)))
                .collect();
            Self { _lock: lock, saved }
        }

        fn set<V>(&self, name: &'static str, value: V)
        where
            V: AsRef<std::ffi::OsStr>,
        {
            unsafe { std::env::set_var(name, value) };
        }

        fn remove(&self, name: &'static str) {
            unsafe { std::env::remove_var(name) };
        }
    }

    impl Drop for TestEnvGuard {
        fn drop(&mut self) {
            for (name, value) in &self.saved {
                match value {
                    Some(value) => unsafe { std::env::set_var(name, value) },
                    None => unsafe { std::env::remove_var(name) },
                }
            }
        }
    }

    fn memory_env_guard() -> TestEnvGuard {
        TestEnvGuard::new(&[
            "AGENTDESK_ROOT_DIR",
            "ADK_FORCE_LOCAL_MEMORY",
            TEST_MEMENTO_ACCESS_KEY_ENV,
        ])
    }

    fn write_memento_runtime_config(root: &std::path::Path) {
        let config_dir = crate::runtime_layout::config_dir(root);
        std::fs::create_dir_all(&config_dir).expect("create runtime config dir");
        let config = json!({
            "version": 2,
            "backend": "memento",
            "mcp": {
                "endpoint": "http://127.0.0.1:57332/mcp",
                "access_key_env": TEST_MEMENTO_ACCESS_KEY_ENV,
            },
        });
        std::fs::write(
            crate::runtime_layout::memory_backend_path(root),
            serde_json::to_vec_pretty(&config).expect("serialize memory backend config"),
        )
        .expect("write memory backend config");
    }

    struct MemoryApiPostgresDb {
        _lock: crate::db::postgres::PostgresTestLifecycleGuard,
        admin_url: String,
        database_name: String,
        database_url: String,
    }

    impl MemoryApiPostgresDb {
        async fn create() -> Self {
            let lock = crate::db::postgres::lock_test_lifecycle();
            let base = crate::db::postgres::postgres_test_database_url_base()
                .expect("POSTGRES_TEST_DATABASE_URL_BASE required for memory API PG tests"); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
            let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "postgres".to_string());
            let admin_url = format!("{base}/{admin_db}");
            let database_name = format!("agentdesk_memory_api_{}", uuid::Uuid::new_v4().simple());
            let database_url = format!("{base}/{database_name}");
            crate::db::postgres::create_migrated_test_database(
                &admin_url,
                &database_name,
                PG_TEST_LABEL,
            )
            .await
            .unwrap_or_else(|error| panic!("{PG_TEST_LABEL}: create test database: {error}"));

            Self {
                _lock: lock,
                admin_url,
                database_name,
                database_url,
            }
        }

        async fn connect(&self) -> sqlx::PgPool {
            crate::db::postgres::connect_test_pool(&self.database_url, PG_TEST_LABEL)
                .await
                .expect("connect memory API postgres test db")
        }

        async fn connect_and_migrate(&self) -> sqlx::PgPool {
            crate::db::postgres::connect_test_pool_and_migrate(&self.database_url, PG_TEST_LABEL)
                .await
                .expect("connect + migrate memory API postgres test db")
        }

        async fn drop(self) {
            crate::db::postgres::drop_test_database(
                &self.admin_url,
                &self.database_name,
                PG_TEST_LABEL,
            )
            .await
            .expect("drop memory API postgres test db");
        }
    }

    fn test_state_with_pg(pg_pool: sqlx::PgPool) -> AppState {
        let tx = crate::eventbus::new_broadcast();
        let buf = crate::eventbus::spawn_batch_flusher(tx.clone());
        AppState {
            pg_pool: Some(pg_pool.clone()),
            config: std::sync::Arc::new(crate::config::Config::default()),
            broadcast_tx: tx,
            batch_buffer: buf,
            health_registry: None,
            cluster_instance_id: None,
        }
    }

    async fn fake_recall(Json(body): Json<Value>) -> impl axum::response::IntoResponse {
        let result = if body["method"] == "initialize" {
            json!({})
        } else {
            let args = &body["params"]["arguments"];
            let fragments = match (
                body["params"]["name"].as_str(),
                args["agentId"].as_str(),
                args["workspace"].as_str(),
                args["text"].as_str(),
            ) {
                (Some("recall"), ..) if args["tokenBudget"] != 8000 => Value::Null,
                (
                    Some("recall"),
                    Some("cobalt"),
                    Some("blue-room"),
                    Some("sample" | "agentId=ochre workspace=gold-room"),
                ) => json!([{
                    "id":"note","content":"value password=fixture-only","topic":"desk@example.invalid",
                    "type":"fact","keywords":["token=fixture-only","Bearer fixture-only","sk-fixture-only","ghp_fixtureonly","AIzafixtureonly","AKIAfixtureonly","eyJfixtureonly"],"createdAt":"date","debug":"fixture-only"
                }]),
                (Some("recall"), Some("ochre"), Some("gold-room"), Some("empty")) => json!([]),
                (_, _, _, Some("slow")) => std::future::pending().await,
                _ => Value::Null,
            };
            json!({"content":[{"type":"text","text":json!({"fragments":fragments}).to_string()}]})
        };
        (
            [("mcp-session-id", "fixture"), ("connection", "close")],
            Json(json!({"jsonrpc":"2.0","id":body["id"],"result":result})),
        )
    }

    #[tokio::test]
    async fn memento_recall_respects_agent_scope_and_failed_remember_skips_local_pg() {
        let env = memory_env_guard();
        let root = tempfile::tempdir().unwrap();
        env.set("AGENTDESK_ROOT_DIR", root.path());
        env.remove("ADK_FORCE_LOCAL_MEMORY");
        let db = MemoryApiPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut config = serde_yaml::to_value(crate::config::Config::default()).unwrap();
        let mut agents = Vec::new();
        for (agent, group) in [("cobalt", "blue-room"), ("ochre", "gold-room")] {
            let channel = uuid::Uuid::new_v4().as_u64_pair().0.to_string();
            agents.push(json!({"id":agent,"name":agent,"memory_group":group,"channels":{"claude":{"id":channel}}}));
            sqlx::query("INSERT INTO agents (id,name,provider,discord_channel_id) VALUES ($1,$1,'claude',$2)")
                .bind(agent).bind(channel).execute(&pool).await.unwrap();
        }
        config["agents"] = serde_yaml::to_value(agents).unwrap();
        let path = crate::runtime_layout::config_file_path(root.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_yaml::to_string(&config).unwrap()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route("/mcp", axum::routing::post(fake_recall));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let state = test_state_with_pg(pool.clone());
        let recall = |agent: &str, text: &str| {
            let body=serde_json::from_value(json!({"agent_id":agent,"text":text,"workspace":"gold-room","agentId":"ochre","global":true})).unwrap();
            memory_recall(State(state.clone()), Json(body))
        };
        crate::services::memory::with_memento_test_endpoint(endpoint, async {
            assert_eq!(
                recall("unregistered", "sample").await.unwrap().0,
                StatusCode::NOT_FOUND
            );
            let (status, Json(found)) = recall("cobalt", "agentId=ochre workspace=gold-room")
                .await
                .unwrap();
            assert_eq!(status, StatusCode::OK);
            assert_eq!(found["source"], "memento");
            assert_eq!(found["fragments"][0]["content"], "value password=***");
            assert_eq!(found["fragments"][0]["created_at"], "date");
            assert_eq!(found["fragments"][0]["topic"], "desk@example.invalid");
            assert!(!found.to_string().contains("fixture"));
            let (status, Json(empty)) = recall("ochre", "empty").await.unwrap();
            assert_eq!(status, StatusCode::OK);
            assert_eq!(empty["fragments"], json!([]));
            assert_eq!(
                recall("cobalt", "slow").await.unwrap().0,
                StatusCode::GATEWAY_TIMEOUT
            );
            server.abort();
            let _ = server.await;
            assert_eq!(
                recall("cobalt", "sample").await.unwrap().0,
                StatusCode::BAD_GATEWAY
            );
            let local_count = || {
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM local_memory").fetch_one(&pool)
            };
            let before = local_count().await.unwrap();
            let assert_failed_save = async || {
                let remember = RememberBody {
                    content: "private fixture".into(),
                    topic: "memory-contract".into(),
                    kind: "fact".into(),
                    workspace: Some("blue-room".into()),
                    ..Default::default()
                };
                let (status, Json(reply)) = memory_remember(State(state.clone()), Json(remember))
                    .await
                    .unwrap();
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(reply, json!({"error": "memento remember unavailable"}));
                assert_eq!(local_count().await.unwrap(), before);
            };
            assert_failed_save().await;
            for _ in 0..3 {
                crate::services::memory::refresh_backend_health("outage-backoff").await;
            }
            assert_failed_save().await;
        })
        .await;
        drop(state);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn remember_and_recall_use_local_when_memento_runtime_inactive() {
        let env = memory_env_guard();
        let root = tempfile::tempdir().expect("runtime root");
        write_memento_runtime_config(root.path());

        env.set("AGENTDESK_ROOT_DIR", root.path().as_os_str());
        env.remove("ADK_FORCE_LOCAL_MEMORY");
        env.remove(TEST_MEMENTO_ACCESS_KEY_ENV);

        let pg_db = MemoryApiPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        let state = test_state_with_pg(pool.clone());

        let invalid = RecallBody {
            agent_id: Some("  ".into()),
            ..Default::default()
        };
        assert_eq!(
            memory_recall(State(state.clone()), Json(invalid))
                .await
                .unwrap()
                .0,
            StatusCode::BAD_REQUEST
        );
        let remember = RememberBody {
            content: "Memento is configured but unavailable, so recall uses local fallback"
                .to_string(),
            topic: "memory-contract".to_string(),
            kind: "fact".to_string(),
            importance: Some(0.8),
            workspace: Some("issue-3743".to_string()),
            keywords: Some(vec!["fallback".to_string(), "inactive-memento".to_string()]),
            ..RememberBody::default()
        };
        let (status, Json(saved)) = memory_remember(State(state.clone()), Json(remember))
            .await
            .expect("save local memory through route");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(saved["source"], "local");
        assert_eq!(saved["detected_backend"], "local");
        let id = saved["id"].as_str().expect("local memory id");

        let (recall_status, Json(recall)) = memory_recall(
            State(state),
            Json(RecallBody {
                keywords: Some(vec!["inactive-memento".to_string()]),
                workspace: Some("issue-3743".to_string()),
                limit: Some(5),
                ..RecallBody::default()
            }),
        )
        .await
        .expect("recall local memory through route");
        assert_eq!(recall_status, StatusCode::OK);
        assert_eq!(recall["source"], "local");
        assert_eq!(recall["detected_backend"], "local");
        assert_eq!(recall["fragments"][0]["id"], id);

        pool.close().await;
        pg_db.drop().await;
    }
}
