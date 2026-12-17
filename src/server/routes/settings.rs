use axum::{Json, extract::State, http::StatusCode};
use serde_json::Value;

use super::AppState;
use crate::error::AppResult;
use crate::services::operator_connectors::OptionalConnectorsResponse;
use crate::services::settings::{
    RuntimeConfigResponse, SettingsConfigEntriesResponse, SettingsConfigPatchResponse,
    SettingsDocument,
};
use adk_runtime::services::dashboard_response::DashboardOkResponse;

/// GET /api/settings
pub async fn get_settings(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<SettingsDocument>)> {
    let body = state.settings_service().get_settings().await?;
    Ok((StatusCode::OK, Json(body)))
}

/// PUT /api/settings
/// Replaces the stored `kv_meta['settings']` JSON object; callers must send a merged payload
/// if they want to preserve hidden keys. Retired legacy settings keys are stripped server-side.
pub async fn put_settings(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> AppResult<(StatusCode, Json<DashboardOkResponse>)> {
    let body = state.settings_service().put_settings(body).await?;
    Ok((StatusCode::OK, Json(body)))
}

/// GET /api/settings/config
/// Returns each whitelisted key with its effective value, baseline, mutability, and
/// restart-behavior metadata so callers can distinguish baseline from live override.
pub async fn get_config_entries(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<SettingsConfigEntriesResponse>)> {
    let body = state.settings_service().get_config_entries().await?;
    Ok((StatusCode::OK, Json(body)))
}

/// PATCH /api/settings/config
/// Writes live overrides for editable whitelisted keys only. Read-only metadata entries
/// such as `server_port` are rejected instead of being persisted as misleading overrides.
pub async fn patch_config_entries(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> AppResult<(StatusCode, Json<SettingsConfigPatchResponse>)> {
    let body = state.settings_service().patch_config_entries(body).await?;
    Ok((StatusCode::OK, Json(body)))
}

/// GET /api/settings/runtime-config
pub async fn get_runtime_config(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<RuntimeConfigResponse>)> {
    let body = state.settings_service().get_runtime_config().await?;
    Ok((StatusCode::OK, Json(body)))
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
    Json(body): Json<Value>,
) -> AppResult<(StatusCode, Json<DashboardOkResponse>)> {
    let body = state.settings_service().put_runtime_config(body).await?;
    Ok((StatusCode::OK, Json(body)))
}
