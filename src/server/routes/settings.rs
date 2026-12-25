use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
};
use serde_json::{Map, Value};

use super::{
    AppState,
    respond::{Reply, ok},
};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::operator_connectors::OptionalConnectorsResponse;

use crate::services::settings::{
    RuntimeConfigResponse, SettingsConfigEntriesResponse, SettingsConfigPatchResponse,
    SettingsDocument, SettingsOkResponse,
};

pub async fn get_settings(State(state): State<AppState>) -> AppResult<Reply<SettingsDocument>> {
    state.settings_service().get_settings().await.map(ok)
}

pub async fn put_settings(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> AppResult<Reply<SettingsOkResponse>> {
    state.settings_service().put_settings(body).await.map(ok)
}

pub async fn get_config_entries(
    State(state): State<AppState>,
) -> AppResult<Reply<SettingsConfigEntriesResponse>> {
    state.settings_service().get_config_entries().await.map(ok)
}

pub async fn patch_config_entries(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> AppResult<Reply<SettingsConfigPatchResponse>> {
    state
        .settings_service()
        .patch_config_entries(body)
        .await
        .map(ok)
}

pub async fn get_runtime_config(
    State(state): State<AppState>,
) -> AppResult<Reply<RuntimeConfigResponse>> {
    state.settings_service().get_runtime_config().await.map(ok)
}

pub async fn get_operator_connectors() -> AppResult<Reply<OptionalConnectorsResponse>> {
    Ok(ok(OptionalConnectorsResponse::current()))
}

pub async fn put_runtime_config(
    State(state): State<AppState>,
    body: Result<Json<Value>, JsonRejection>,
) -> AppResult<Reply<SettingsOkResponse>> {
    let body = Value::Object(runtime_config_object(body)?);
    state
        .settings_service()
        .put_runtime_config(body)
        .await
        .map(ok)
}

pub async fn patch_runtime_config(
    State(state): State<AppState>,
    body: Result<Json<Value>, JsonRejection>,
) -> AppResult<Reply<RuntimeConfigResponse>> {
    state
        .settings_service()
        .patch_runtime_config(runtime_config_object(body)?)
        .await
        .map(ok)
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
