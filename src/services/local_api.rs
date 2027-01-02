use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{Method, RequestBuilder};
use serde::Serialize;
use serde_json::Value;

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

fn request(ctx: &DirectApiContext, method: Method, path: &str) -> RequestBuilder {
    let origin = crate::config::local_api_url(ctx.api_port, "");
    let mut request = client()
        .request(method, crate::config::local_api_url(ctx.api_port, path))
        .header(reqwest::header::ORIGIN, origin.as_str())
        .header(reqwest::header::REFERER, origin);
    if let Some((name, value)) = crate::logging::intake_timing::loopback_header()
        && let Ok(value) = reqwest::header::HeaderValue::from_str(&value)
    {
        request = request.header(name, value);
    }
    request
}

async fn send(
    method: Method,
    path: &str,
    fill: impl FnOnce(RequestBuilder) -> RequestBuilder,
) -> Result<reqwest::Response, String> {
    let ctx = load_context()?;
    let sent = fill(request(&ctx, method, path)).send().await;
    sent.map_err(|error| format!("direct runtime API {path}: {error}"))
}

async fn request_query<Q>(method: Method, path: &str, query: &Q) -> Result<Value, String>
where
    Q: Serialize + ?Sized,
{
    read_response(send(method, path, |request| request.query(query)).await?).await
}

async fn request_body<B>(method: Method, path: &str, body: &B) -> Result<Value, String>
where
    B: Serialize + ?Sized,
{
    read_response(send(method, path, |request| request.json(body)).await?).await
}

pub async fn answer_choice(body: &Value) -> Result<Value, String> {
    request_body(Method::POST, "/api/decision", body).await
}

pub async fn restart_delegation(worker: &str, ticket: &str) -> Result<Value, String> {
    let worker = crate::services::session_forwarding::encode_path_segment(worker);
    let path = format!("/api/agents/{worker}/handoff");
    request_body(
        Method::POST,
        &path,
        &serde_json::json!({"restart_ticket":ticket}),
    )
    .await
}

pub fn delegation_pool() -> Result<sqlx::PgPool, String> {
    load_context()?
        .pg_pool
        .ok_or_else(|| "delegation store unavailable".into())
}

pub enum IntakeFailure {
    Refused(String),
    Unconfirmed(String),
}

async fn submit_intake(
    path: &str,
    fill: impl FnOnce(RequestBuilder) -> RequestBuilder,
) -> Result<Value, IntakeFailure> {
    let response = send(Method::POST, path, fill)
        .await
        .map_err(IntakeFailure::Unconfirmed)?;
    let refused = response.status().is_client_error();
    read_response(response).await.map_err(|error| {
        if refused {
            IntakeFailure::Refused(error)
        } else {
            IntakeFailure::Unconfirmed(error)
        }
    })
}

pub async fn schedule_prompt(body: &Value) -> Result<Value, IntakeFailure> {
    submit_intake("/api/routines", |request| request.json(body)).await
}

pub async fn hand_off(
    agent: &str,
    body: &Value,
    pressed_at: DateTime<Utc>,
) -> Result<Value, IntakeFailure> {
    let agent = crate::services::session_forwarding::encode_path_segment(agent);
    let path = format!("/api/agents/{agent}/handoff");
    let press = human_press(pressed_at);
    submit_intake(&path, |request| {
        request.header(HUMAN_PRESS, press).json(body)
    })
    .await
}

pub const HUMAN_PRESS: &str = "x-agentdesk-human-press";

fn press_secret() -> &'static str {
    static SECRET: OnceLock<String> = OnceLock::new();
    SECRET.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

pub fn human_press(at: DateTime<Utc>) -> String {
    format!("{}.{}", press_secret(), at.timestamp_millis())
}

pub fn human_pressed_at(press: &str) -> Option<DateTime<Utc>> {
    let (secret, at) = press.split_once('.')?;
    if secret != press_secret() {
        return None;
    }
    DateTime::from_timestamp_millis(at.parse().ok()?)
}

pub async fn stop_automation(id: &str) -> Result<Value, String> {
    let body = serde_json::json!({"action": "stop", "scope": "item", "id": id});
    request_body(Method::POST, "/api/automations/control", &body).await
}

pub async fn listening() -> bool {
    let probe = send(Method::GET, "/api/auth/session", |request| request);
    probe.await.is_ok()
}

pub async fn end_channel_turn(channel: u64) -> Result<bool, String> {
    let path = format!("/api/turns/{channel}/cancel");
    let response = send(Method::POST, &path, |request| request).await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(false);
    }
    read_response(response).await.map(|_| true)
}

pub async fn close_session(session_key: &str, reason: &str) -> Result<Value, String> {
    let key = crate::services::session_forwarding::encode_path_segment(session_key);
    let path = format!("/api/sessions/{key}/force-kill");
    request_body(
        Method::POST,
        &path,
        &serde_json::json!({ "reason": reason }),
    )
    .await
}

#[derive(Debug, thiserror::Error)]
pub enum ArtifactReadError {
    #[error("artifact not found")]
    Missing,
    #[error("artifact exceeds the read limit")]
    TooLarge,
    #[error("{0}")]
    Unavailable(String),
}

pub async fn artifact(hash: &str, limit: usize) -> Result<Vec<u8>, ArtifactReadError> {
    use ArtifactReadError::{Missing, TooLarge, Unavailable};
    let path = format!("/api/project-artifacts/{hash}");
    let failed = |error: reqwest::Error| Unavailable(error.to_string());
    let response = send(Method::GET, &path, |request| request)
        .await
        .map_err(Unavailable)?;
    match response.status() {
        reqwest::StatusCode::NOT_FOUND => return Err(Missing),
        reqwest::StatusCode::PAYLOAD_TOO_LARGE => return Err(TooLarge),
        _ => (),
    }
    let mut response = response.error_for_status().map_err(failed)?;
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if chunk.len() > limit - bytes.len() {
            return Err(TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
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
    let response = request(&ctx, Method::POST, "/api/dispatched-sessions/webhook")
        .query(&[("expected_turn_nonce", expected_turn_nonce)])
        .json(&body)
        .send()
        .await
        .map_err(|error| format!("terminal session hook: {error}"))?;
    read_response(response).await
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

pub async fn get_kv_value_async(
    pool: Option<&sqlx::PgPool>,
    setting: crate::db::postgres::shared_config::Setting<'_>,
) -> Result<Option<String>, String> {
    let pool = match pool {
        Some(pool) => pool.clone(),
        None => load_context()?
            .pg_pool
            .ok_or_else(|| "direct runtime pg context is unavailable".to_string())?,
    };
    let read = sqlx::query_scalar(
        "SELECT value FROM kv_meta WHERE setting_name=$1 AND scope_key=$2
         AND (expires_at IS NULL OR expires_at > NOW()) LIMIT 1",
    );
    read.bind(setting.0)
        .bind(setting.1)
        .fetch_optional(&pool)
        .await
        .map_err(|err| format!("load pg kv_meta {}:{}: {err}", setting.0, setting.1))
}

pub async fn post_card_input(path: &str, body: &Value) -> Result<reqwest::Response, String> {
    send(Method::POST, path, |request| request.json(body)).await
}
