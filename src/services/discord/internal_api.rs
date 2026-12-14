use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use reqwest::Method;
use serde::Serialize;
use serde_json::Value;

use crate::services::dispatches::LinkDispatchThreadBody;

#[derive(Clone)]
struct DirectApiContext {
    api_port: u16,
    pg_pool: Option<sqlx::PgPool>,
}

static DIRECT_API_CONTEXT: OnceLock<RwLock<Option<DirectApiContext>>> = OnceLock::new();
static DIRECT_API_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn context_slot() -> &'static RwLock<Option<DirectApiContext>> {
    DIRECT_API_CONTEXT.get_or_init(|| RwLock::new(None))
}

fn client() -> &'static reqwest::Client {
    DIRECT_API_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("direct runtime API client")
    })
}

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    static SCOPED_API_CONTEXT: DirectApiContext;
}

fn load_context() -> Result<DirectApiContext, String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(ctx) = SCOPED_API_CONTEXT.try_with(Clone::clone) {
        return Ok(ctx);
    }
    let guard = context_slot()
        .read()
        .map_err(|err| format!("direct runtime API context lock failed: {err}"))?;
    guard
        .as_ref()
        .cloned()
        .ok_or_else(|| "direct runtime API context is unavailable".to_string())
}

pub fn init(api_port: u16, pg_pool: Option<sqlx::PgPool>) {
    if let Ok(mut guard) = context_slot().write() {
        *guard = Some(DirectApiContext { api_port, pg_pool });
    }
}

/// Runs `fut` against a task-local API port without mutating process-global state.
#[cfg(any(test, feature = "test-support"))]
pub async fn with_scoped_for_tests<F: std::future::Future>(
    api_port: u16,
    pg_pool: Option<sqlx::PgPool>,
    fut: F,
) -> F::Output {
    SCOPED_API_CONTEXT
        .scope(DirectApiContext { api_port, pg_pool }, fut)
        .await
}

fn api_url(ctx: &DirectApiContext, path: &str) -> String {
    crate::config::local_api_url(ctx.api_port, path)
}

fn api_origin(ctx: &DirectApiContext) -> String {
    format!("http://{}:{}", crate::config::loopback(), ctx.api_port)
}

fn into_result(status: reqwest::StatusCode, body: Value) -> Result<Value, String> {
    if status.is_success() {
        Ok(body)
    } else {
        Err(body
            .get("error")
            .and_then(|value| value.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{}: {}", status, body)))
    }
}

async fn read_response(response: reqwest::Response) -> Result<Value, String> {
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or_else(
        |error| serde_json::json!({ "error": format!("invalid direct API response: {error}") }),
    );
    into_result(status, body)
}

/// Names the caller's intake trace so the loopback handler's DB work counts toward it.
fn timing_header() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some((name, value)) = crate::logging::intake_timing::loopback_header()
        && let Ok(value) = reqwest::header::HeaderValue::from_str(&value)
    {
        headers.insert(name, value);
    }
    headers
}

async fn request_json(method: Method, path: &str) -> Result<Value, String> {
    let ctx = load_context()?;
    let response = client()
        .request(method, api_url(&ctx, path))
        .header(reqwest::header::ORIGIN, api_origin(&ctx))
        .header(reqwest::header::REFERER, api_origin(&ctx))
        .headers(timing_header())
        .send()
        .await
        .map_err(|error| format!("direct runtime API {path}: {error}"))?;
    read_response(response).await
}

async fn request_query<Q>(method: Method, path: &str, query: &Q) -> Result<Value, String>
where
    Q: Serialize + ?Sized,
{
    let ctx = load_context()?;
    let response = client()
        .request(method, api_url(&ctx, path))
        .query(query)
        .header(reqwest::header::ORIGIN, api_origin(&ctx))
        .header(reqwest::header::REFERER, api_origin(&ctx))
        .headers(timing_header())
        .send()
        .await
        .map_err(|error| format!("direct runtime API {path}: {error}"))?;
    read_response(response).await
}

async fn request_body<B>(method: Method, path: &str, body: &B) -> Result<Value, String>
where
    B: Serialize + ?Sized,
{
    let ctx = load_context()?;
    let response = client()
        .request(method, api_url(&ctx, path))
        .json(body)
        .header(reqwest::header::ORIGIN, api_origin(&ctx))
        .header(reqwest::header::REFERER, api_origin(&ctx))
        .headers(timing_header())
        .send()
        .await
        .map_err(|error| format!("direct runtime API {path}: {error}"))?;
    read_response(response).await
}

/// `GET /api/agents/{id}/input-result`; the id is a checked delegation worker id.
pub async fn get_input_result(agent_id: &str, origin_id: &str) -> Result<Value, String> {
    let path = format!("/api/agents/{agent_id}/input-result");
    request_query(Method::GET, &path, &[("origin_id", origin_id)]).await
}

pub async fn stop_delegated_turn(
    agent: &str,
    origin: &str,
    execution: &str,
) -> Result<Value, String> {
    request_body(
        Method::POST,
        &format!("/api/agents/{agent}/turn/stop"),
        &serde_json::json!({"origin_id":origin,"execution_id":execution}),
    )
    .await
}

pub async fn lookup_dispatch_info(dispatch_id: &str) -> Result<Value, String> {
    let mut params = HashMap::new();
    params.insert("dispatch_id".to_string(), dispatch_id.to_string());
    request_query(Method::GET, "/api/internal/card-thread", &params).await
}

pub async fn lookup_dispatch_type(dispatch_id: &str) -> Result<Option<String>, String> {
    let body = lookup_dispatch_info(dispatch_id).await?;
    Ok(body
        .get("dispatch_type")
        .and_then(|value| value.as_str())
        .map(str::to_string))
}

pub async fn link_dispatch_thread(body: LinkDispatchThreadBody) -> Result<Value, String> {
    request_body(Method::POST, "/api/internal/link-dispatch-thread", &body).await
}

pub async fn lookup_pending_dispatch_for_thread(thread_id: u64) -> Result<Value, String> {
    let mut params = HashMap::new();
    params.insert("thread_id".to_string(), thread_id.to_string());
    request_query(
        Method::GET,
        "/api/internal/pending-dispatch-for-thread",
        &params,
    )
    .await
}

pub async fn hook_session(
    body: crate::services::dispatched_sessions::HookSessionBody,
) -> Result<Value, String> {
    request_body(Method::POST, "/api/dispatched-sessions/webhook", &body).await
}

pub async fn hook_session_terminal(
    body: crate::services::dispatched_sessions::HookSessionBody,
    expected_turn_nonce: &str,
) -> Result<Value, String> {
    let ctx = load_context()?;
    let response = client()
        .post(api_url(&ctx, "/api/dispatched-sessions/webhook"))
        .query(&[("expected_turn_nonce", expected_turn_nonce)])
        .json(&body)
        .header(reqwest::header::ORIGIN, api_origin(&ctx))
        .header(reqwest::header::REFERER, api_origin(&ctx))
        .headers(timing_header())
        .send()
        .await
        .map_err(|error| format!("terminal session hook: {error}"))?;
    read_response(response).await
}

pub async fn mark_session_idle_if_not_newer_live(
    session_key: &str,
    provider: &str,
    agent_id: Option<&str>,
    cutoff: chrono::DateTime<chrono::Utc>,
) -> Result<bool, String> {
    let ctx = load_context()?;
    let Some(pool) = ctx.pg_pool else {
        return Err("postgres pool unavailable".to_string());
    };

    let row = sqlx::query(
        "UPDATE sessions
            SET status = 'idle',
                provider = $2,
                agent_id = COALESCE(NULLIF(BTRIM($3::TEXT), ''), agent_id),
                last_heartbeat = NOW()
          WHERE session_key = $1
            AND NOT (
                lower(COALESCE(status, '')) IN ('turn_active', 'working')
                AND last_heartbeat IS NOT NULL
                AND last_heartbeat > $4
            )
          RETURNING session_key",
    )
    .bind(session_key)
    .bind(provider)
    .bind(agent_id)
    .bind(cutoff)
    .fetch_optional(&pool)
    .await
    .map_err(|error| format!("mark session idle for {session_key}: {error}"))?;

    Ok(row.is_some())
}

pub async fn delete_session(session_key: &str) -> Result<Value, String> {
    request_query(
        Method::DELETE,
        "/api/dispatched-sessions/webhook",
        &crate::services::dispatched_sessions::DeleteSessionQuery {
            session_key: session_key.to_string(),
            provider: None,
        },
    )
    .await
}

pub async fn clear_stale_session_id(session_id: &str) -> Result<Value, String> {
    request_body(
        Method::POST,
        "/api/dispatched-sessions/clear-stale-session-id",
        &serde_json::json!({ "session_id": session_id }),
    )
    .await
}

pub async fn clear_session_id(session_key: &str) -> Result<Value, String> {
    request_body(
        Method::POST,
        "/api/dispatched-sessions/clear-session-id",
        &serde_json::json!({ "session_key": session_key }),
    )
    .await
}

pub async fn get_provider_session_id(
    session_key: &str,
    provider: Option<&str>,
) -> Result<Value, String> {
    request_query(
        Method::GET,
        "/api/dispatched-sessions/claude-session-id",
        &crate::services::dispatched_sessions::DeleteSessionQuery {
            session_key: session_key.to_string(),
            provider: provider.map(str::to_string),
        },
    )
    .await
}

pub async fn fetch_dispatch(dispatch_id: &str) -> Result<Value, String> {
    request_json(Method::GET, &format!("/api/dispatches/{dispatch_id}")).await
}

/// Outcome of a PATCH /api/dispatches/{id} call.
///
/// `Conflict` distinguishes the case where the dispatch row is already in a
/// terminal status (HTTP 409) from a transport / 5xx error (`Err`). Callers
/// completing dispatches must NOT run a DB-write fallback on `Conflict` —
/// the row is already final and overwriting it would clobber the prior
/// result (#2194 regression risk).
#[derive(Debug)]
pub enum DispatchUpdateOutcome {
    // #3034: parsed success body retained for symmetry/diagnostics; callers
    // match `Updated(_)` (only the `Conflict` body is read, for the 409 path).
    Updated(#[allow(dead_code)] Value),
    Conflict { body: Value },
}

pub async fn update_dispatch(
    dispatch_id: &str,
    body: crate::services::dispatches::UpdateDispatchBody,
) -> Result<DispatchUpdateOutcome, String> {
    update_dispatch_request(dispatch_id, Some(&body)).await
}

pub async fn publish_dispatch_update(dispatch_id: &str) -> Result<DispatchUpdateOutcome, String> {
    update_dispatch_request(dispatch_id, None).await
}

async fn update_dispatch_request(
    dispatch_id: &str,
    body: Option<&crate::services::dispatches::UpdateDispatchBody>,
) -> Result<DispatchUpdateOutcome, String> {
    let ctx = load_context()?;
    let path = format!("/api/dispatches/{dispatch_id}");
    let mut request = client()
        .request(Method::PATCH, api_url(&ctx, &path))
        .header(reqwest::header::ORIGIN, api_origin(&ctx))
        .header(reqwest::header::REFERER, api_origin(&ctx))
        .headers(timing_header());
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("direct runtime API {path}: {error}"))?;
    let status = response.status();
    let body_value = response.json::<Value>().await.unwrap_or_else(
        |error| serde_json::json!({ "error": format!("invalid direct API response: {error}") }),
    );
    if status.is_success() {
        Ok(DispatchUpdateOutcome::Updated(body_value))
    } else if status == reqwest::StatusCode::CONFLICT {
        Ok(DispatchUpdateOutcome::Conflict { body: body_value })
    } else {
        Err(body_value
            .get("error")
            .and_then(|value| value.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{}: {}", status, body_value)))
    }
}

pub async fn submit_review_decision(
    body: crate::services::review_decision::ReviewDecisionBody,
) -> Result<Value, String> {
    request_body(Method::POST, "/api/reviews/decision", &body).await
}

pub async fn submit_review_verdict(
    body: crate::services::review_decision::SubmitVerdictBody,
) -> Result<Value, String> {
    request_body(Method::POST, "/api/reviews/verdict", &body).await
}

pub fn set_kv_value(key: &str, value: &str) -> Result<(), String> {
    let ctx = load_context()?;
    let Some(pool) = ctx.pg_pool.as_ref() else {
        return Err("direct runtime pg context is unavailable".to_string());
    };
    let key = key.to_string();
    let value = value.to_string();
    crate::utils::async_bridge::block_on_pg_result(
        pool,
        move |bridge_pool| async move {
            sqlx::query(
                "INSERT INTO kv_meta (key, value, expires_at)
                 VALUES ($1, $2, NULL)
                 ON CONFLICT (key) DO UPDATE
                 SET value = EXCLUDED.value,
                     expires_at = EXCLUDED.expires_at",
            )
            .bind(&key)
            .bind(&value)
            .execute(&bridge_pool)
            .await
            .map_err(|err| format!("upsert pg kv_meta {key}: {err}"))?;
            Ok(())
        },
        |error| error,
    )
}

fn direct_pg_pool() -> Result<sqlx::PgPool, String> {
    load_context()?
        .pg_pool
        .ok_or_else(|| "direct runtime pg context is unavailable".to_string())
}

pub fn get_kv_value(key: &str) -> Result<Option<String>, String> {
    let pool = direct_pg_pool()?;
    let key = key.to_string();
    crate::utils::async_bridge::block_on_pg_result(
        &pool,
        move |pool| async move { get_kv_value_async(Some(&pool), &key).await },
        |error| error,
    )
}

pub async fn get_kv_value_async(
    pool: Option<&sqlx::PgPool>,
    key: &str,
) -> Result<Option<String>, String> {
    let pool = match pool {
        Some(pool) => pool.clone(),
        None => direct_pg_pool()?,
    };
    sqlx::query_scalar::<_, String>(
        "SELECT value
         FROM kv_meta
         WHERE key = $1
           AND (expires_at IS NULL OR expires_at > NOW())
         LIMIT 1",
    )
    .bind(key)
    .fetch_optional(&pool)
    .await
    .map_err(|err| format!("load pg kv_meta {key}: {err}"))
}

pub fn take_kv_value(key: &str) -> Result<Option<String>, String> {
    let ctx = load_context()?;
    let Some(pool) = ctx.pg_pool.as_ref() else {
        return Err("direct runtime pg context is unavailable".to_string());
    };
    let key = key.to_string();
    crate::utils::async_bridge::block_on_pg_result(
        pool,
        move |bridge_pool| async move {
            sqlx::query_scalar::<_, String>(
                "DELETE FROM kv_meta
                 WHERE key = $1
                   AND (expires_at IS NULL OR expires_at > NOW())
                 RETURNING value",
            )
            .bind(&key)
            .fetch_optional(&bridge_pool)
            .await
            .map_err(|err| format!("take pg kv_meta {key}: {err}"))
        },
        |error| error,
    )
}

pub(crate) fn delete_kv_value(key: &str) -> Result<(), String> {
    let ctx = load_context()?;
    let Some(pool) = ctx.pg_pool.as_ref() else {
        return Err("direct runtime pg context is unavailable".to_string());
    };
    let key = key.to_string();
    crate::utils::async_bridge::block_on_pg_result(
        pool,
        move |bridge_pool| async move {
            sqlx::query("DELETE FROM kv_meta WHERE key = $1")
                .bind(&key)
                .execute(&bridge_pool)
                .await
                .map_err(|err| format!("delete pg kv_meta {key}: {err}"))?;
            Ok(())
        },
        |error| error,
    )
}

pub fn clear_kv_prefix(prefix: &str) -> Result<(), String> {
    let ctx = load_context()?;
    let Some(pool) = ctx.pg_pool.as_ref() else {
        return Err("direct runtime pg context is unavailable".to_string());
    };
    let prefix_text = prefix.to_string();
    let pattern = format!("{prefix}%");
    crate::utils::async_bridge::block_on_pg_result(
        pool,
        move |bridge_pool| async move {
            sqlx::query("DELETE FROM kv_meta WHERE key LIKE $1")
                .bind(&pattern)
                .execute(&bridge_pool)
                .await
                .map_err(|err| format!("delete pg kv_meta prefix {prefix_text}: {err}"))?;
            Ok(())
        },
        |error| error,
    )
}
