use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::json;

use super::AppState;
use super::agents_turn_target::resolve_agent_turn_target;
use super::auth::HumanInputCaller;
use super::respond::{Reply, fail, turn_pool};
use crate::db::decisions::requests::{self, PublicationState};
use crate::services::chat::decisions::{
    self, Ask, AskError, followup, publication, requester, worker,
};

#[derive(serde::Serialize)]
struct AskResponse {
    ok: bool,
    request_id: uuid::Uuid,
    created: bool,
    #[serde(flatten)]
    publication: crate::db::decisions::requests::Publication,
    #[serde(flatten)]
    chat: Option<serde_json::Value>,
}

#[derive(serde::Serialize)]
struct ShowResponse {
    ok: bool,
    #[serde(flatten)]
    request: requests::RequestRow,
    #[serde(flatten)]
    chat: Option<serde_json::Value>,
}

pub async fn ask(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<Ask>, axum::extract::rejection::JsonRejection>,
) -> Result<Reply, Reply> {
    let mut body = match body {
        Ok(Json(body)) => body,
        Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return Err(fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                decisions::images::RULE,
            ));
        }
        Err(error) => return Err(fail(error.status(), error.body_text())),
    };
    let pool = turn_pool(state.pg_pool_ref())?;
    let Some(capability) = capability(&headers) else {
        return Err(fail(StatusCode::BAD_REQUEST, "decision_owner_required"));
    };
    let registry = state.health_registry.as_deref();
    let channel = body.target.as_ref().map(|target| target.channel_id.trim());
    if channel.is_none() && !body.record_only {
        return Err(fail(StatusCode::BAD_REQUEST, "target_required"));
    }
    let hint = body.provider_hint.as_deref();
    let target = resolve_agent_turn_target(pool, registry, &body.agent_id, hint, channel);
    let target = target.await?;
    let scope = (target.logical_channel(), target.channel_id);
    if let Some(recipient) = body.recipient() {
        let unavailable = || fail(StatusCode::SERVICE_UNAVAILABLE, "decision_bot_unavailable");
        let logical = crate::domain::ids::ChannelId::new(scope.0);
        let bot = registry
            .ok_or_else(unavailable)?
            .shared_for_provider_on_channel(&target.provider, logical)
            .await
            .ok_or_else(unavailable)?;
        if matches!(&body.recipient, Some(decisions::Recipient::Direct { dm_only }) if dm_only.trim()=="owner")
        {
            let owner = bot
                .settings
                .read()
                .await
                .owner_user_id
                .filter(|id| *id != 0)
                .ok_or_else(unavailable)?;
            body.recipient = Some(decisions::Recipient::Direct {
                dm_only: owner.to_string(),
            });
        } else if !publication::may_receive(&bot, recipient).await {
            return Err(fail(StatusCode::FORBIDDEN, "recipient_not_allowed"));
        }
    }
    let (request_id, created, mut publication) = decisions::store(pool, &body, scope, &capability)
        .await
        .map_err(ask_error)?;
    if let (PublicationState::Pending, Some(registry)) =
        (publication.publication, state.health_registry.as_ref())
    {
        if let Err(error) = worker::publish_now(
            pool,
            registry.clone(),
            crate::services::chat::outbound::bot_http::clients(&registry).clone(),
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
        chat: publication::chat_reply(&publication),
        publication,
    };
    Ok((status, Json(json!(answer))))
}

fn ask_error(error: AskError) -> Reply {
    match error {
        AskError::Unclear(error, message) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error":error,"message":message})),
        ),
        AskError::Invalid(rule @ ("decision_post_too_long" | decisions::images::RULE)) => {
            fail(StatusCode::UNPROCESSABLE_ENTITY, rule)
        }
        AskError::Invalid(rule) => fail(StatusCode::BAD_REQUEST, rule),
        AskError::Conflict => fail(StatusCode::CONFLICT, "idempotency_conflict"),
        AskError::Storage(error) => {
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
) -> Result<Json<serde_json::Value>, Reply> {
    let (pool, id, capability) = owned(&state, &headers, &id)?;
    let request = requests::load_owned(pool, id, &capability)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "decision read failed");
            store_unavailable()
        })?
        .ok_or_else(not_request_owner)?;
    let waiting = request.lifecycle == requests::Lifecycle::Open;
    let answer = ShowResponse {
        ok: true,
        chat: waiting
            .then(|| publication::chat_reply(&request.publication))
            .flatten(),
        request,
    };
    Ok(Json(json!(answer)))
}

fn capability(headers: &HeaderMap) -> Option<String> {
    requester::hash(headers.get(requester::HEADER)?.to_str().ok()?)
}

fn owned<'a>(
    state: &'a AppState,
    headers: &HeaderMap,
    id: &str,
) -> Result<(&'a sqlx::PgPool, uuid::Uuid, String), Reply> {
    let pool = turn_pool(state.pg_pool_ref())?;
    let id = uuid::Uuid::parse_str(id.trim())
        .map_err(|_| fail(StatusCode::BAD_REQUEST, "invalid_request_id"))?;
    let capability = capability(headers).ok_or_else(not_request_owner)?;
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
) -> Result<Reply, Reply> {
    let (pool, id, capability) = owned(&state, &headers, &id)?;
    let key = said.idempotency_key.as_deref();
    answer(followup::reply(pool, (id, &capability), key, &said.body).await)
}

pub async fn close(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(said): Json<FollowupBody>,
) -> Result<Reply, Reply> {
    let (pool, id, capability) = owned(&state, &headers, &id)?;
    answer(followup::close(pool, (id, &capability), &said.body).await)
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
) -> Result<Reply, Reply> {
    let (pool, id, capability) = owned(&state, &headers, &id)?;
    answer(followup::result(pool, (id, &capability), &said.body).await)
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

fn answer(result: Result<bool, followup::Refused>) -> Result<Reply, Reply> {
    use followup::Refused::{Conflict, Invalid, NotOwner, Storage};
    let created = result.map_err(|error| match error {
        NotOwner => not_request_owner(),
        Conflict(reason) => fail(StatusCode::CONFLICT, reason),
        Invalid(reason) => fail(StatusCode::UNPROCESSABLE_ENTITY, reason),
        Storage(error) => {
            tracing::warn!(%error, "decision followup was not stored");
            store_unavailable()
        }
    })?;
    let status = if created {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(json!({"ok": true, "created": created}))))
}
