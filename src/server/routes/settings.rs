use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use serde_json::{Map, Value};

use super::AppState;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::operator_connectors::OptionalConnectorsResponse;

use crate::services::settings::{
    RuntimeConfigResponse, SettingsConfigEntriesResponse, SettingsConfigPatchResponse,
    SettingsDocument, SettingsOkResponse,
};

/// GET /api/settings
pub async fn get_settings(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<SettingsDocument>)> {
    Ok((
        StatusCode::OK,
        Json(state.settings_service().get_settings().await?),
    ))
}

/// PUT /api/settings
/// Replaces the stored `kv_meta['settings']` JSON object; callers must send a merged payload
/// if they want to preserve hidden keys. Retired legacy settings keys are stripped server-side.
pub async fn put_settings(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> AppResult<(StatusCode, Json<SettingsOkResponse>)> {
    Ok((
        StatusCode::OK,
        Json(state.settings_service().put_settings(body).await?),
    ))
}

/// GET /api/settings/config
/// Returns each whitelisted key with its effective value, baseline, mutability, and
/// restart-behavior metadata so callers can distinguish baseline from live override.
pub async fn get_config_entries(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<SettingsConfigEntriesResponse>)> {
    Ok((
        StatusCode::OK,
        Json(state.settings_service().get_config_entries().await?),
    ))
}

/// PATCH /api/settings/config
/// Writes live overrides for editable whitelisted keys only. Read-only metadata entries
/// such as `server_port` are rejected instead of being persisted as misleading overrides.
pub async fn patch_config_entries(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> AppResult<(StatusCode, Json<SettingsConfigPatchResponse>)> {
    Ok((
        StatusCode::OK,
        Json(state.settings_service().patch_config_entries(body).await?),
    ))
}

/// GET /api/settings/runtime-config
pub async fn get_runtime_config(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<RuntimeConfigResponse>)> {
    Ok((
        StatusCode::OK,
        Json(state.settings_service().get_runtime_config().await?),
    ))
}

/// GET /api/settings/operator-connectors
pub async fn get_operator_connectors() -> AppResult<(StatusCode, Json<OptionalConnectorsResponse>)>
{
    Ok((StatusCode::OK, Json(OptionalConnectorsResponse::current())))
}

/// PUT /api/settings/runtime-config applies a metadata-less update or explicit replacement.
/// A supplied `__runtimeConfigExplicitKeys` list is authoritative (including empty); without
/// it, known submitted keys become explicit and existing explicit overrides are retained.
pub async fn put_runtime_config(
    State(state): State<AppState>,
    body: Result<Json<Value>, JsonRejection>,
) -> AppResult<(StatusCode, Json<SettingsOkResponse>)> {
    let body = Value::Object(runtime_config_object(body)?);
    Ok((
        StatusCode::OK,
        Json(state.settings_service().put_runtime_config(body).await?),
    ))
}

pub async fn patch_runtime_config(
    State(state): State<AppState>,
    body: Result<Json<Value>, JsonRejection>,
) -> AppResult<(StatusCode, Json<RuntimeConfigResponse>)> {
    Ok((
        StatusCode::OK,
        Json(
            state
                .settings_service()
                .patch_runtime_config(runtime_config_object(body)?)
                .await?,
        ),
    ))
}

fn runtime_config_object(
    body: Result<Json<Value>, JsonRejection>,
) -> AppResult<Map<String, Value>> {
    match body {
        Ok(Json(Value::Object(values))) => Ok(values),
        Ok(_) => Err(AppError::bad_request(
            "runtime configuration must be an object",
        )),
        Err(error) => Err(AppError::new(
            error.status(),
            ErrorCode::Validation,
            "invalid runtime configuration JSON",
        )),
    }
}
