use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::json;

use super::AppState;
use super::agents_turn_target::resolve_agent_turn_target;
use super::auth::HumanInputCaller;
use super::respond::{POOL_UNAVAILABLE, Reply, fail};
use crate::services::discord::decisions::{self, Ask, AskError, publication, requester};

#[derive(serde::Serialize)]
struct AskResponse {
    ok: bool,
    request_id: uuid::Uuid,
    created: bool,
    #[serde(flatten)]
    publication: crate::db::decisions::requests::Publication,
}

/// The caller extractor answers before the body is read. The body names the agent and target;
/// the header carries the capability whose hash becomes the request's owner.
pub async fn ask(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Ask>,
) -> Reply {
    let Some(pool) = state.pg_pool_ref() else {
        return fail(StatusCode::SERVICE_UNAVAILABLE, POOL_UNAVAILABLE);
    };
    let presented = headers.get(requester::HEADER).and_then(|v| v.to_str().ok());
    let Some(capability) = presented.and_then(requester::hash) else {
        return fail(StatusCode::BAD_REQUEST, "decision_owner_required");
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
        Ok((request_id, created, saved)) => {
            use crate::db::decisions::requests::PublicationState;
            let publication = match registry {
                Some(registry)
                    if matches!(
                        saved.publication,
                        PublicationState::Pending
                            | PublicationState::Disabled
                            | PublicationState::Activating
                    ) =>
                {
                    match publication::publish(
                        pool,
                        registry,
                        request_id,
                        scope.0,
                        &target.provider,
                    )
                    .await
                    {
                        Ok(publication) => publication,
                        Err(error) => {
                            tracing::warn!(%request_id, %error, "decision publication deferred");
                            saved
                        }
                    }
                }
                _ => saved,
            };
            let status = match publication.publication {
                PublicationState::Open if created => StatusCode::CREATED,
                PublicationState::PostFailed => StatusCode::BAD_GATEWAY,
                _ => StatusCode::ACCEPTED,
            };
            (
                status,
                Json(json!(AskResponse {
                    ok: status.is_success(),
                    request_id,
                    created,
                    publication,
                })),
            )
        }
        Err(AskError::Invalid("decision_post_too_long")) => {
            fail(StatusCode::UNPROCESSABLE_ENTITY, "decision_post_too_long")
        }
        Err(AskError::Invalid(rule)) => fail(StatusCode::BAD_REQUEST, rule),
        Err(AskError::Conflict) => fail(StatusCode::CONFLICT, "idempotency_conflict"),
        Err(AskError::Storage(error)) => {
            tracing::warn!(%error, "decision ask was not stored");
            fail(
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
) -> Reply {
    let Some(pool) = state.pg_pool_ref() else {
        return fail(StatusCode::SERVICE_UNAVAILABLE, POOL_UNAVAILABLE);
    };
    let Ok(id) = uuid::Uuid::parse_str(id.trim()) else {
        return fail(StatusCode::BAD_REQUEST, "invalid_request_id");
    };
    let presented = headers.get(requester::HEADER).and_then(|v| v.to_str().ok());
    let Some(capability) = presented.and_then(requester::hash) else {
        return fail(StatusCode::FORBIDDEN, "not_request_owner");
    };
    match crate::db::decisions::requests::load_owned(pool, id, &capability).await {
        Ok(Some(request)) => {
            let mut body = json!(request);
            body["ok"] = true.into();
            (StatusCode::OK, Json(body))
        }
        Ok(None) => fail(StatusCode::FORBIDDEN, "not_request_owner"),
        Err(error) => {
            tracing::warn!(%error, "decision read failed");
            fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "decision_store_unavailable",
            )
        }
    }
}
