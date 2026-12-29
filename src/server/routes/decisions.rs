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
use crate::db::decisions::requests::{self, PublicationState};
use crate::services::discord::decisions::{
    self, Ask, AskError, followup, publication, requester, worker,
};

#[derive(serde::Serialize)]
struct AskResponse {
    ok: bool,
    request_id: uuid::Uuid,
    created: bool,
    #[serde(flatten)]
    publication: crate::db::decisions::requests::Publication,
}

pub async fn ask(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<Ask>, axum::extract::rejection::JsonRejection>,
) -> Reply {
    let body = match body {
        Ok(Json(body)) => body,
        Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return fail(StatusCode::UNPROCESSABLE_ENTITY, decisions::images::RULE);
        }
        Err(error) => return fail(error.status(), error.body_text()),
    };
    let Some(pool) = state.pg_pool_ref() else {
        return fail(StatusCode::SERVICE_UNAVAILABLE, POOL_UNAVAILABLE);
    };
    let presented = headers.get(requester::HEADER).and_then(|v| v.to_str().ok());
    let Some(capability) = presented.and_then(requester::hash) else {
        return fail(StatusCode::BAD_REQUEST, "decision_owner_required");
    };
    let registry = state.health_registry.as_deref();
    let channel = body.target.as_ref().map(|target| target.channel_id.trim());
    if channel.is_none() && !body.record_only {
        return fail(StatusCode::BAD_REQUEST, "target_required");
    }
    let hint = body.provider_hint.as_deref();
    let target = resolve_agent_turn_target(pool, registry, &body.agent_id, hint, channel);
    let target = match target.await {
        Ok(target) => target,
        Err(refused) => return refused,
    };
    let scope = (target.logical_channel(), target.channel_id);
    if let Some(recipient) = body.recipient() {
        let bot = match registry {
            Some(registry) => {
                let logical = crate::domain::ids::ChannelId::new(scope.0);
                registry
                    .shared_for_provider_on_channel(&target.provider, logical)
                    .await
            }
            None => None,
        };
        let Some(bot) = bot else {
            return fail(StatusCode::SERVICE_UNAVAILABLE, "decision_bot_unavailable");
        };
        if !publication::may_receive(&bot, recipient).await {
            return fail(StatusCode::FORBIDDEN, "recipient_not_allowed");
        }
    }
    match decisions::store(pool, &body, scope, &capability).await {
        Ok((request_id, created, mut publication)) => {
            if let (PublicationState::Pending, Some(registry)) =
                (publication.publication, state.health_registry.as_ref())
            {
                if let Err(error) = worker::publish_now(
                    pool,
                    registry.clone(),
                    crate::services::discord::outbound::bot_http::clients(&registry).clone(),
                    request_id,
                )
                .await
                {
                    tracing::warn!(%request_id, %error, "decision publication deferred");
                }
                if let Ok(Some(now)) = requests::load(pool, request_id).await {
                    publication = now.publication;
                }
            }
            let status = match publication.publication {
                PublicationState::Disabled if created => StatusCode::CREATED,
                PublicationState::PostFailed => StatusCode::BAD_GATEWAY,
                _ => StatusCode::ACCEPTED,
            };
            let ok = status.is_success();
            let answer = AskResponse {
                ok,
                request_id,
                created,
                publication,
            };
            (status, Json(json!(answer)))
        }
        Err(AskError::Unclear(error, message)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error":error,"message":message})),
        ),
        Err(AskError::Invalid(rule @ ("decision_post_too_long" | decisions::images::RULE))) => {
            fail(StatusCode::UNPROCESSABLE_ENTITY, rule)
        }
        Err(AskError::Invalid(rule)) => fail(StatusCode::BAD_REQUEST, rule),
        Err(AskError::Conflict) => fail(StatusCode::CONFLICT, "idempotency_conflict"),
        Err(AskError::Storage(error)) => {
            tracing::warn!(%error, "decision ask was not stored");
            store_unavailable()
        }
    }
}

pub async fn show(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Reply {
    let (pool, id, capability) = match owned(&state, &headers, &id) {
        Ok(owned) => owned,
        Err(refused) => return refused,
    };
    match requests::load_owned(pool, id, &capability).await {
        Ok(Some(request)) => {
            let mut body = json!(request);
            body["ok"] = true.into();
            (StatusCode::OK, Json(body))
        }
        Ok(None) => not_request_owner(),
        Err(error) => {
            tracing::warn!(%error, "decision read failed");
            store_unavailable()
        }
    }
}

fn owned<'a>(
    state: &'a AppState,
    headers: &HeaderMap,
    id: &str,
) -> Result<(&'a sqlx::PgPool, uuid::Uuid, String), Reply> {
    let pool = (state.pg_pool_ref())
        .ok_or_else(|| fail(StatusCode::SERVICE_UNAVAILABLE, POOL_UNAVAILABLE))?;
    let id = uuid::Uuid::parse_str(id.trim())
        .map_err(|_| fail(StatusCode::BAD_REQUEST, "invalid_request_id"))?;
    let presented = headers.get(requester::HEADER).and_then(|v| v.to_str().ok());
    let capability = (presented.and_then(requester::hash)).ok_or_else(not_request_owner)?;
    Ok((pool, id, capability))
}

#[derive(serde::Deserialize)]
pub struct FollowupBody {
    body: String,
    #[serde(default)]
    idempotency_key: Option<String>,
}

pub async fn reply(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(said): Json<FollowupBody>,
) -> Reply {
    match owned(&state, &headers, &id) {
        Ok((pool, id, capability)) => {
            let key = said.idempotency_key.as_deref();
            answer(followup::reply(pool, (id, &capability), key, &said.body).await)
        }
        Err(refused) => refused,
    }
}

pub async fn close(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(said): Json<FollowupBody>,
) -> Reply {
    match owned(&state, &headers, &id) {
        Ok((pool, id, capability)) => {
            answer(followup::close(pool, (id, &capability), &said.body).await)
        }
        Err(refused) => refused,
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultBody {
    body: String,
}

pub async fn result(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(said): Json<ResultBody>,
) -> Reply {
    match owned(&state, &headers, &id) {
        Ok((pool, id, capability)) => {
            answer(followup::result(pool, (id, &capability), &said.body).await)
        }
        Err(refused) => refused,
    }
}

fn store_unavailable() -> Reply {
    fail(
        StatusCode::SERVICE_UNAVAILABLE,
        "decision_store_unavailable",
    )
}

fn not_request_owner() -> Reply {
    fail(StatusCode::FORBIDDEN, "not_request_owner")
}

fn answer(result: Result<bool, followup::Refused>) -> Reply {
    use followup::Refused::{Conflict, Invalid, NotOwner, Storage};
    match result {
        Ok(created) => {
            let status = if created {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            };
            (status, Json(json!({"ok": true, "created": created})))
        }
        Err(NotOwner) => not_request_owner(),
        Err(Conflict(reason)) => fail(StatusCode::CONFLICT, reason),
        Err(Invalid(reason)) => fail(StatusCode::UNPROCESSABLE_ENTITY, reason),
        Err(Storage(error)) => {
            tracing::warn!(%error, "decision followup was not stored");
            store_unavailable()
        }
    }
}
