use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::request_actor::{DashboardState, OriginRule, SignedIn, require_owner, same_origin};
use super::respond::{database_unavailable, refusal, strict_body};
use crate::db::decisions::discussion::{Admission, Source};
use crate::db::decisions::inbox::{self, Entry};
use crate::db::decisions::requests::{self, RequestRow};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::discord::decisions::discussion;

const OPINION_LIMIT: usize = 1_800;

fn not_found() -> AppError {
    refusal(
        StatusCode::NOT_FOUND,
        ErrorCode::NotFound,
        "decision_not_found",
        "decision not found",
    )
}

fn bad_request(reason: &str, message: &str) -> AppError {
    refusal(
        StatusCode::BAD_REQUEST,
        ErrorCode::Validation,
        reason,
        message,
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

fn revalidated(headers: &HeaderMap, body: impl Serialize) -> AppResult<Response> {
    let body = serde_json::to_string(&body).map_err(|err| AppError::internal(err.to_string()))?;
    let etag = super::etag::json_etag(&body);
    let mut response = super::etag::revalidate(headers, &etag, || {
        ([(header::CONTENT_TYPE, "application/json")], body).into_response()
    });
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(response)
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

fn default_limit() -> i64 {
    50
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

fn cursor_after(status: Status, last: &Entry) -> String {
    let position = json!([
        status.lifecycle(),
        last.created_at.timestamp_micros(),
        last.request_id
    ]);
    URL_SAFE_NO_PAD.encode(position.to_string())
}

fn cursor_position(status: Status, cursor: &str) -> Option<(DateTime<Utc>, Uuid)> {
    let position = URL_SAFE_NO_PAD.decode(cursor).ok()?;
    let (filter, micros, id): (Option<String>, i64, Uuid) =
        serde_json::from_slice(&position).ok()?;
    let at = DateTime::from_timestamp_micros(micros)?;
    (filter.as_deref() == status.lifecycle()).then_some((at, id))
}

pub(super) async fn list(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    query: Result<Query<InboxQuery>, QueryRejection>,
) -> AppResult<Response> {
    let Query(query) = query.map_err(|error| bad_request("invalid_query", &error.body_text()))?;
    if !(1..=200).contains(&query.limit) {
        return Err(bad_request("invalid_query", "limit must be 1 to 200"));
    }
    let before = match query.cursor.as_deref() {
        Some(cursor) => Some(
            cursor_position(query.status, cursor)
                .ok_or_else(|| bad_request("invalid_cursor", "read again from the first page"))?,
        ),
        None => None,
    };
    let pool = state.pool()?;
    let limit = query.limit as usize;
    let (open_count, mut decisions) =
        inbox::page(pool, query.status.lifecycle(), before, query.limit + 1)
            .await
            .map_err(database_unavailable)?;
    let more = decisions.len() > limit;
    decisions.truncate(limit);
    let next_cursor = decisions
        .last()
        .filter(|_| more)
        .map(|last| cursor_after(query.status, last));
    revalidated(
        &headers,
        DecisionPageResponse {
            open_count,
            decisions,
            next_cursor,
        },
    )
}

pub(super) async fn detail(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
) -> AppResult<Response> {
    let id = Uuid::try_parse(&request_id).map_err(|_| not_found())?;
    let pool = state.pool()?;
    let decision = inbox::detail(pool, id)
        .await
        .map_err(database_unavailable)?
        .ok_or_else(not_found)?;
    revalidated(&headers, DecisionDetailResponse { decision })
}

async fn asked(pool: &PgPool, request_id: &str) -> AppResult<RequestRow> {
    let id = Uuid::try_parse(request_id).map_err(|_| not_found())?;
    let request = requests::load(pool, id).await;
    request.map_err(database_unavailable)?.ok_or_else(not_found)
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
    headers: HeaderMap,
    Path(request_id): Path<String>,
    body: Result<Json<Selection>, JsonRejection>,
) -> AppResult<Response> {
    same_origin(&origin, &headers)?;
    let owner = require_owner(&state, &headers).await?;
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
    let request = asked(pool, request_id).await?;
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
    let now = inbox::entry(pool, request.request_id)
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
    headers: HeaderMap,
    Path(request_id): Path<String>,
    body: Result<Json<Opinion>, JsonRejection>,
) -> AppResult<Response> {
    same_origin(&origin, &headers)?;
    let owner = require_owner(&state, &headers).await?;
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
    let request = asked(pool, request_id).await?;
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
