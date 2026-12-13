//! JSON reply shapes shared by route handlers.

use axum::{Json, http::StatusCode};
use poise::serenity_prelude::ChannelId;
use serde_json::{Value, json};

use crate::error::{AppError, ErrorCode};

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

/// The missing-pool refusal as an `AppError` (`code: config`).
pub(super) fn pool_unavailable_error() -> AppError {
    AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Config,
        POOL_UNAVAILABLE,
    )
}
