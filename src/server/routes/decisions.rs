//! `POST /api/decisions` stores an agent's Decision request under the hash of its requester's
//! capability; `GET /api/decisions/{id}` reads it back to that requester only. Nothing is posted.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};

use super::AppState;
use super::agents_turn_target::resolve_agent_turn_target;
use super::auth::HumanInputCaller;
use crate::services::discord::decisions::{self, Ask, AskError, requester};

type RouteResponse = (StatusCode, Json<Value>);

#[derive(serde::Serialize)]
struct AskResponse {
    ok: bool,
    request_id: uuid::Uuid,
    created: bool,
    #[serde(flatten)]
    publication: crate::db::decisions::requests::Publication,
}

fn failure(status: StatusCode, error: &str) -> RouteResponse {
    (status, Json(json!({"ok": false, "error": error})))
}

/// The caller extractor answers before the body is read. The body names the agent and target;
/// the header carries the capability whose hash becomes the request's owner.
pub async fn ask(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Ask>,
) -> RouteResponse {
    let Some(pool) = state.pg_pool_ref() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "postgres pool unavailable");
    };
    let presented = headers.get(requester::HEADER).and_then(|v| v.to_str().ok());
    let Some(capability) = presented.and_then(requester::hash) else {
        return failure(StatusCode::BAD_REQUEST, "decision_owner_required");
    };
    let registry = state.health_registry.as_deref();
    let (hint, channel) = (body.provider_hint.as_deref(), body.target.channel_id.trim());
    let target = resolve_agent_turn_target(pool, registry, &body.agent_id, hint, Some(channel));
    let target = match target.await {
        Ok(target) => target,
        Err(refused) => return refused,
    };
    let scope = (target.logical_channel(), target.channel_id);
    match decisions::store(pool, &body, scope, &capability).await {
        Ok((request_id, created, publication)) => (
            StatusCode::ACCEPTED,
            Json(json!(AskResponse {
                ok: true,
                request_id,
                created,
                publication
            })),
        ),
        Err(AskError::Invalid(rule)) => failure(StatusCode::BAD_REQUEST, rule),
        Err(AskError::Conflict) => failure(StatusCode::CONFLICT, "idempotency_conflict"),
        Err(AskError::Storage(error)) => {
            tracing::warn!(%error, "decision ask was not stored");
            failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "decision_store_unavailable",
            )
        }
    }
}

/// The stored question and options, for the capability that asked them. No capability, another
/// requester's and an unknown id answer alike, and no capability or hash is part of a read.
pub async fn show(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> RouteResponse {
    let Some(pool) = state.pg_pool_ref() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "postgres pool unavailable");
    };
    let Ok(id) = uuid::Uuid::parse_str(id.trim()) else {
        return failure(StatusCode::BAD_REQUEST, "invalid_request_id");
    };
    let presented = headers.get(requester::HEADER).and_then(|v| v.to_str().ok());
    let Some(capability) = presented.and_then(requester::hash) else {
        return failure(StatusCode::FORBIDDEN, "not_request_owner");
    };
    match crate::db::decisions::requests::load_owned(pool, id, &capability).await {
        Ok(Some(request)) => {
            let mut body = json!(request);
            body["ok"] = true.into();
            (StatusCode::OK, Json(body))
        }
        Ok(None) => failure(StatusCode::FORBIDDEN, "not_request_owner"),
        Err(error) => {
            tracing::warn!(%error, "decision read failed");
            failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "decision_store_unavailable",
            )
        }
    }
}
