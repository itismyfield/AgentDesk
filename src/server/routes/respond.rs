//! JSON reply shapes shared by route handlers.

use axum::{Json, extract::rejection::JsonRejection, http::StatusCode};
use poise::serenity_prelude::ChannelId;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::error::{AppError, AppResult, ErrorCode};

pub(super) type Reply = (StatusCode, Json<Value>);

pub(super) const POOL_UNAVAILABLE: &str = "postgres pool unavailable";

/// `{"error"}` with `status`; the body is the shared `utils::api` error body.
pub(super) fn error(status: StatusCode, error: impl std::fmt::Display) -> Reply {
    (status, crate::utils::api::bad_request(error).1)
}

pub(super) fn channel_id(raw: &str) -> Result<ChannelId, Reply> {
    match raw.trim().parse::<u64>() {
        Ok(id) if id != 0 => Ok(ChannelId::new(id)),
        _ => Err(error(StatusCode::BAD_REQUEST, "invalid channel_id")),
    }
}

pub(super) fn ok(body: Value) -> Reply {
    (StatusCode::OK, Json(body))
}

/// `{"ok": false, "error"}`, the refusal shape of the agent turn and human-input routes.
pub(super) fn fail(status: StatusCode, error: impl AsRef<str>) -> Reply {
    (status, Json(json!({"ok": false, "error": error.as_ref()})))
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

pub(super) fn dashboard_pool(state: &super::AppState) -> AppResult<&PgPool> {
    state
        .pg_pool_ref()
        .ok_or_else(|| database_unavailable(POOL_UNAVAILABLE))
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

pub(super) fn strict_body<T>(body: Result<Json<T>, JsonRejection>) -> AppResult<T> {
    body.map(|Json(body)| body).map_err(|error| {
        refusal(
            StatusCode::BAD_REQUEST,
            ErrorCode::Validation,
            "invalid_body",
            &error.body_text(),
        )
    })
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
