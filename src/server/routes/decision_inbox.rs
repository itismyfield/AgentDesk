use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::etag::revalidated;
use super::request_actor::{
    DashboardState, DeviceUser, OriginRule, Presented, SignedIn, require_connected, same_origin,
    signed_in,
};
use super::respond::{
    cursor_position, database_unavailable, default_limit, next_cursor, page_limit, refusal,
    strict_body, strict_query,
};
use crate::db::decisions::discussion::{Admission, Source};
use crate::db::decisions::inbox::{self, Entry};
use crate::db::decisions::requests::{self, RequestRow};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::chat::decisions::discussion;

const OPINION_LIMIT: usize = 1_800;

fn not_found() -> AppError {
    refusal(
        StatusCode::NOT_FOUND,
        ErrorCode::NotFound,
        "decision_not_found",
        "decision not found",
    )
}

fn conflict(reason: &str, message: &str) -> AppError {
    refusal(StatusCode::CONFLICT, ErrorCode::Conflict, reason, message)
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct DecisionPageResponse {
    open_count: i64,
    decisions: Vec<Entry>,
    next_cursor: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct DecisionDetailResponse {
    decision: Entry,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct DecisionSelectionResponse {
    recorded: bool,
    lifecycle: requests::Lifecycle,
    selection: Option<inbox::Selection>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct DecisionOpinionResponse {
    recorded: bool,
    event_id: Uuid,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Open,
    Selecting,
    Closed,
    All,
}

impl Status {
    fn lifecycle(self) -> Option<&'static str> {
        match self {
            Self::Open => Some("open"),
            Self::Selecting => Some("selecting"),
            Self::Closed => Some("closed"),
            Self::All => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InboxQuery {
    #[serde(default)]
    status: Status,
    #[serde(default = "default_limit")]
    limit: i64,
    cursor: Option<String>,
}

fn viewer(session: &Option<SignedIn>) -> Option<&str> {
    session
        .as_ref()
        .filter(|s| s.is_connected)
        .map(|s| s.user.discord_user_id.as_str())
}

fn personal(session: Option<SignedIn>, mut response: Response) -> AppResult<Response> {
    use axum::http::{HeaderValue, header};
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Cookie"));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    Ok(match session {
        Some(s) => s.answer(response),
        None => response,
    })
}

pub(super) async fn list(
    State(state): State<DashboardState>,
    device: Option<Extension<DeviceUser>>,
    headers: HeaderMap,
    query: Result<Query<InboxQuery>, QueryRejection>,
) -> AppResult<Response> {
    let query = strict_query(query)?;
    let limit = page_limit(query.limit)?;
    let session = signed_in(&state, Presented::new(&headers, device)).await?;
    let who = viewer(&session);
    let scope = json!([query.status.lifecycle(), who]);
    let before = cursor_position(&scope, query.cursor.as_deref())?;
    let pool = state.pool()?;
    let (open_count, mut decisions) =
        inbox::page(pool, query.status.lifecycle(), before, query.limit + 1, who)
            .await
            .map_err(database_unavailable)?;
    let config = crate::config::snapshot();
    for entry in &mut decisions {
        entry.resolve_agent_name(config.as_deref());
    }
    let at = |last: &Entry| json!([last.created_at, last.request_id]);
    let next_cursor = next_cursor(&mut decisions, limit, &scope, at);
    personal(
        session,
        revalidated(
            &headers,
            DecisionPageResponse {
                open_count,
                decisions,
                next_cursor,
            },
        )?,
    )
}

pub(super) async fn detail(
    State(state): State<DashboardState>,
    device: Option<Extension<DeviceUser>>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
) -> AppResult<Response> {
    let (_, session, decision) =
        visible(&state, Presented::new(&headers, device), &request_id).await?;
    personal(
        session,
        revalidated(&headers, DecisionDetailResponse { decision })?,
    )
}

async fn visible(
    state: &DashboardState,
    presented: Presented<'_>,
    request_id: &str,
) -> AppResult<(Uuid, Option<SignedIn>, Entry)> {
    let id = Uuid::try_parse(request_id).map_err(|_| not_found())?;
    let session = signed_in(state, presented).await?;
    let mut entry = inbox::detail(state.pool()?, id, viewer(&session))
        .await
        .map_err(database_unavailable)?
        .ok_or_else(not_found)?;
    entry.resolve_agent_name(crate::config::snapshot().as_deref());
    Ok((id, session, entry))
}

pub(super) async fn image(
    State(state): State<DashboardState>,
    Extension(registry): Extension<
        Option<std::sync::Arc<crate::services::chat::status::HealthRegistry>>,
    >,
    headers: HeaderMap,
    Path((request_id, index)): Path<(String, usize)>,
) -> AppResult<Response> {
    use axum::http::header;
    use axum::response::IntoResponse;
    let (id, session, _) = visible(&state, Presented::from(&headers), &request_id).await?;
    if index >= crate::services::chat::decisions::images::COUNT {
        return Err(not_found());
    }
    let pool = state.pool()?;
    let request = requests::load(pool, id)
        .await
        .map_err(database_unavailable)?
        .ok_or_else(not_found)?;
    let (mime, bytes) = crate::services::chat::decisions::images::displayed(
        pool,
        registry.as_deref(),
        &request,
        index,
    )
    .await
    .ok_or_else(not_found)?;
    let mut response = personal(
        session,
        (
            [
                (header::CONTENT_TYPE, mime),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
    )?;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    Ok(response)
}

async fn asked(pool: &PgPool, request_id: &str, actor: &SignedIn) -> AppResult<RequestRow> {
    let id = Uuid::try_parse(request_id).map_err(|_| not_found())?;
    let request = requests::load(pool, id).await;
    let request = request
        .map_err(database_unavailable)?
        .ok_or_else(not_found)?;
    if request.recipient.as_ref() != Some(&actor.user.discord_user_id) {
        if request.scope == "dm" {
            return Err(not_found());
        }
        if !actor.is_owner {
            return Err(refusal(
                StatusCode::FORBIDDEN,
                ErrorCode::Policy,
                "owner_required",
                "only the recipient or owner may answer",
            ));
        }
    }
    Ok(request)
}

async fn admit(
    pool: &PgPool,
    request: &RequestRow,
    owner: &SignedIn,
    idempotency_key: Option<Uuid>,
    picks: Option<&[i16]>,
    text: &str,
) -> AppResult<Admission> {
    let actor = owner
        .user
        .discord_user_id
        .parse()
        .map_err(|_| AppError::internal("session has no Discord user"))?;
    let by = (actor, owner.user.name.as_str());
    let input = (by, Source::Dashboard { idempotency_key });
    discussion::admit(pool, request, input, picks, text)
        .await
        .map_err(database_unavailable)
}

fn already_selected() -> AppError {
    conflict("already_selected", "another selection was recorded first")
}

fn closed() -> AppError {
    conflict("decision_closed", "the decision is closed")
}

fn not_published() -> AppError {
    conflict(
        "decision_not_published",
        "the decision is not published yet",
    )
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Selection {
    One { option_ordinal: i64 },
    Many { option_ordinals: Vec<i64> },
}

pub(super) async fn select(
    State(state): State<DashboardState>,
    Extension(origin): Extension<OriginRule>,
    device: Option<Extension<DeviceUser>>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
    body: Result<Json<Selection>, JsonRejection>,
) -> AppResult<Response> {
    let presented = Presented::new(&headers, device);
    same_origin(&origin, presented)?;
    let owner = require_connected(&state, presented, false).await?;
    let answer = record_selection(&state, &owner, &request_id, body).await;
    Ok(owner.answer(answer))
}

async fn record_selection(
    state: &DashboardState,
    owner: &SignedIn,
    request_id: &str,
    body: Result<Json<Selection>, JsonRejection>,
) -> AppResult<(StatusCode, Json<DecisionSelectionResponse>)> {
    let wanted = match strict_body(body)? {
        Selection::One { option_ordinal } => vec![option_ordinal],
        Selection::Many { option_ordinals } => option_ordinals,
    };
    let pool = state.pool()?;
    let request = asked(pool, request_id, owner).await?;
    let mut picks: Vec<i16> = (1..=request.options.len() as i16).collect();
    picks.retain(|n| wanted.contains(&i64::from(*n)));
    if picks.len() != wanted.len() || (picks.len() != 1 && !request.multiple) {
        return Err(refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::Validation,
            "option_not_found",
            "the decision has no such option",
        ));
    }
    let recorded = match admit(pool, &request, owner, None, Some(&picks), "").await? {
        Admission::Recorded(_) => true,
        Admission::AlreadySelected(_) | Admission::Repeated { .. } => false,
        Admission::Closed => return Err(closed()),
        Admission::NotPublished => return Err(not_published()),
    };
    let now = inbox::entry(pool, request.request_id, Some(&owner.user.discord_user_id))
        .await
        .map_err(database_unavailable)?
        .ok_or_else(not_found)?;
    let same = |chosen: &inbox::Selection| chosen.ordinals == picks;
    if !now.selection.0.as_ref().is_some_and(same) {
        return Err(already_selected().with_context("selection", now.selection));
    }
    let status = if recorded {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(DecisionSelectionResponse {
            recorded,
            lifecycle: now.lifecycle,
            selection: now.selection.0,
        }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Opinion {
    text: String,
    idempotency_key: Uuid,
}

pub(super) async fn opine(
    State(state): State<DashboardState>,
    Extension(origin): Extension<OriginRule>,
    device: Option<Extension<DeviceUser>>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
    body: Result<Json<Opinion>, JsonRejection>,
) -> AppResult<Response> {
    let presented = Presented::new(&headers, device);
    same_origin(&origin, presented)?;
    let owner = require_connected(&state, presented, false).await?;
    let answer = record_opinion(&state, &owner, &request_id, body).await;
    Ok(owner.answer(answer))
}

async fn record_opinion(
    state: &DashboardState,
    owner: &SignedIn,
    request_id: &str,
    body: Result<Json<Opinion>, JsonRejection>,
) -> AppResult<(StatusCode, Json<DecisionOpinionResponse>)> {
    let said = strict_body(body)?;
    let units = said.text.encode_utf16().count();
    if said.text.trim().is_empty() || units > OPINION_LIMIT {
        return Err(refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::Validation,
            "opinion_length",
            "an opinion is 1 to 1800 UTF-16 units",
        ));
    }
    let pool = state.pool()?;
    let request = asked(pool, request_id, owner).await?;
    let key = Some(said.idempotency_key);
    let (status, recorded, event_id) =
        match admit(pool, &request, owner, key, None, &said.text).await? {
            Admission::Recorded(event_id) => (StatusCode::CREATED, true, event_id),
            Admission::Repeated {
                event_id,
                same_text: true,
            } => (StatusCode::OK, false, event_id),
            Admission::Repeated { .. } => {
                return Err(conflict(
                    "idempotency_conflict",
                    "the idempotency key was used for another text",
                ));
            }
            Admission::AlreadySelected(_) => return Err(already_selected()),
            Admission::Closed => return Err(closed()),
            Admission::NotPublished => return Err(not_published()),
        };
    Ok((status, Json(DecisionOpinionResponse { recorded, event_id })))
}
