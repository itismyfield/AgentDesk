use crate::domain::ids::ChannelId;
use axum::extract::Query;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::{Json, http::StatusCode};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::error::{AppError, AppResult, ErrorCode};

pub(super) type Reply<T = Value> = (StatusCode, Json<T>);

pub(super) const POOL_UNAVAILABLE: &str = "postgres pool unavailable";

pub(super) fn error(status: StatusCode, error: impl std::fmt::Display) -> Reply {
    (status, crate::utils::api::bad_request(error).1)
}

pub(super) fn present<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

pub(super) fn trimmed_nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

pub(super) fn registry_unavailable() -> Reply {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "health registry unavailable in this runtime",
    )
}

pub(super) fn channel_registry(state: &super::AppState) -> Result<&super::HealthRegistry, Reply> {
    state
        .health_registry
        .as_deref()
        .ok_or_else(registry_unavailable)
}

pub(super) fn invalid_body(error: impl std::fmt::Display) -> Reply {
    crate::utils::api::bad_request(format!("invalid body: {error}"))
}

pub(super) fn channel_id(raw: &str) -> Result<ChannelId, Reply> {
    match raw.trim().parse::<u64>() {
        Ok(id) if id != 0 => Ok(ChannelId::new(id)),
        _ => Err(error(StatusCode::BAD_REQUEST, "invalid channel_id")),
    }
}

pub(super) fn ok<T>(body: T) -> Reply<T> {
    (StatusCode::OK, Json(body))
}

pub(super) use adk_chat::agents_turn_target::target_error as fail;

pub(super) fn turn_pool(state: &super::AppState) -> Result<&PgPool, Reply> {
    state
        .pg_pool_ref()
        .ok_or_else(|| fail(StatusCode::SERVICE_UNAVAILABLE, POOL_UNAVAILABLE))
}

pub(super) fn pool_unavailable() -> Reply {
    error(StatusCode::SERVICE_UNAVAILABLE, POOL_UNAVAILABLE)
}

pub(super) fn refusal(
    status: StatusCode,
    code: ErrorCode,
    reason: &str,
    message: &str,
) -> AppError {
    AppError::new(status, code, message).with_context("reason", reason)
}

pub(super) fn database_unavailable(error: impl std::fmt::Display) -> AppError {
    tracing::warn!(%error, "dashboard request could not use postgres");
    refusal(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Database,
        "database_unavailable",
        "database unavailable",
    )
}

fn bad_request(reason: &str, message: &str) -> AppError {
    let status = StatusCode::BAD_REQUEST;
    refusal(status, ErrorCode::Validation, reason, message)
}

pub(super) fn strict_body<T>(body: Result<Json<T>, JsonRejection>) -> AppResult<T> {
    body.map(|Json(body)| body)
        .map_err(|error| bad_request("invalid_body", &error.body_text()))
}

pub(super) fn strict_query<T>(query: Result<Query<T>, QueryRejection>) -> AppResult<T> {
    query
        .map(|Query(query)| query)
        .map_err(|error| bad_request("invalid_query", &error.body_text()))
}

pub(super) fn default_limit() -> i64 {
    50
}

pub(super) fn page_limit(limit: i64) -> AppResult<usize> {
    match limit {
        1..=200 => Ok(limit as usize),
        _ => Err(bad_request("invalid_query", "limit must be 1 to 200")),
    }
}

pub(super) fn cursor_position<T: DeserializeOwned>(
    scope: &Value,
    cursor: Option<&str>,
) -> AppResult<Option<T>> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let decoded = URL_SAFE_NO_PAD.decode(cursor).ok();
    let position: Option<(Value, T)> =
        decoded.and_then(|position| serde_json::from_slice(&position).ok());
    match position {
        Some((of, at)) if of == *scope => Ok(Some(at)),
        _ => Err(bad_request(
            "invalid_cursor",
            "read again from the first page",
        )),
    }
}

pub(super) fn next_cursor<T>(
    rows: &mut Vec<T>,
    limit: usize,
    scope: &Value,
    at: impl Fn(&T) -> Value,
) -> Option<String> {
    let more = rows.len() > limit;
    rows.truncate(limit);
    let last = rows.last().filter(|_| more)?;
    Some(URL_SAFE_NO_PAD.encode(json!([scope, at(last)]).to_string()))
}

fn require_pool(pool: Option<&PgPool>, code: ErrorCode) -> AppResult<&PgPool> {
    pool.ok_or_else(|| AppError::new(StatusCode::SERVICE_UNAVAILABLE, code, POOL_UNAVAILABLE))
}

pub(super) fn require_db_pool(pool: Option<&PgPool>) -> AppResult<&PgPool> {
    require_pool(pool, ErrorCode::Database)
}

pub(super) fn require_config_pool(pool: Option<&PgPool>) -> AppResult<&PgPool> {
    require_pool(pool, ErrorCode::Config)
}
