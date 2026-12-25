use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;

use crate::db::campaigns::deploy_checks::{HumanResult, Rollout, Seen};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::server::campaign_deploy_checks::{self, Ports};

use super::AppState;

pub const BODY_LIMIT_BYTES: usize = 32 * 1024;

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    DeployComplete(Rollout),
    HumanResult(HumanResult),
}

pub async fn event(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<Event>, JsonRejection>,
) -> AppResult<(StatusCode, Json<Seen>)> {
    let supplied = super::super::auth::extract_bearer(&headers);
    let expected = state
        .config
        .server
        .auth_token
        .as_deref()
        .filter(|token| !token.trim().is_empty());
    if !expected.zip(supplied).is_some_and(|(expected, supplied)| {
        crate::utils::auth::constant_time_token_eq(expected, supplied)
    }) {
        return Err(AppError::new(
            StatusCode::UNAUTHORIZED,
            ErrorCode::Policy,
            "campaign deploy-check requires an explicit administrator bearer",
        ));
    }
    let Json(event) = body.map_err(|rejection| {
        let status = match rejection {
            JsonRejection::JsonDataError(_) => StatusCode::UNPROCESSABLE_ENTITY,
            other => other.status(),
        };
        AppError::new(status, ErrorCode::Validation, "invalid deploy-check event")
    })?;
    let pool = state.require_pg_pool()?;
    let ports = Ports::new(
        pool,
        state.config.clone(),
        state.cluster_instance_id.clone(),
    )
    .ok_or_else(|| AppError::internal("deploy-check witness client is unavailable"))?;
    let seen = match event {
        Event::DeployComplete(rollout) => {
            match campaign_deploy_checks::receive(pool, &id, rollout, &ports).await {
                Ok(seen) if !seen.duplicate => {
                    if let Err(error) = campaign_deploy_checks::tick_one(pool, &id, &ports).await {
                        tracing::warn!(campaign = id, %error, "deploy-check wake failed");
                    }
                    Ok(seen)
                }
                result => result,
            }
        }
        Event::HumanResult(result) => {
            campaign_deploy_checks::human_result(pool, &id, result, &ports).await
        }
    }
    .map_err(super::error)?;
    let status = if seen.duplicate {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((status, Json(seen)))
}
