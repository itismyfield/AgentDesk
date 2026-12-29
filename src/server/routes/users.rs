use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};

use super::etag::revalidated;
use super::request_actor::{DashboardState, OriginRule, SignedIn, require_owner, same_origin};
use super::respond::{database_unavailable, present, refusal, strict_body};
use crate::db::dashboard_users::{self, DashboardUser, Edit};
use crate::error::{AppError, AppResult, ErrorCode};

const NAME_LIMIT: usize = 80;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct UserListResponse {
    users: Vec<DashboardUser>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct UserResponse {
    user: DashboardUser,
}

pub(super) fn not_found() -> AppError {
    refusal(
        StatusCode::NOT_FOUND,
        ErrorCode::NotFound,
        "user_not_found",
        "user not found",
    )
}

fn invalid(reason: &str, message: &str) -> AppError {
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    refusal(status, ErrorCode::Validation, reason, message)
}

fn named(name: &str) -> AppResult<&str> {
    let name = name.trim();
    match name.chars().count() {
        1..=NAME_LIMIT => Ok(name),
        _ => Err(invalid("name_invalid", "name must be 1 to 80 characters")),
    }
}

fn colored(color: &str) -> AppResult<&str> {
    let digits = color.strip_prefix('#').unwrap_or("");
    match digits.len() == 6 && digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        true => Ok(color),
        false => Err(invalid("color_invalid", "color must be #RRGGBB")),
    }
}

async fn owner(
    state: &DashboardState,
    origin: &OriginRule,
    headers: &HeaderMap,
) -> AppResult<SignedIn> {
    same_origin(origin, headers)?;
    require_owner(state, headers).await
}

pub(super) async fn list(
    State(state): State<DashboardState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let users = dashboard_users::list(state.pool()?).await;
    let users = users.map_err(database_unavailable)?;
    revalidated(&headers, UserListResponse { users })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    name: String,
    color: String,
    discord_user_id: String,
}

pub(super) async fn create(
    State(state): State<DashboardState>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
    body: Result<Json<Create>, JsonRejection>,
) -> AppResult<Response> {
    let owner = owner(&state, &origin, &headers).await?;
    let added = add(&state, body).await;
    Ok(owner.answer(added.map(|user| (StatusCode::CREATED, Json(UserResponse { user })))))
}

async fn add(
    state: &DashboardState,
    body: Result<Json<Create>, JsonRejection>,
) -> AppResult<DashboardUser> {
    let body = strict_body(body)?;
    let (name, color) = (named(&body.name)?, colored(&body.color)?);
    let discord_user_id = body.discord_user_id.parse().ok().filter(|id| *id != 0);
    let discord_user_id = discord_user_id.ok_or_else(|| {
        let message = "discord_user_id must be a Discord user id";
        invalid("discord_user_id_invalid", message)
    })?;
    let added = dashboard_users::add_member(state.pool()?, name, color, discord_user_id).await;
    added.map_err(database_unavailable)?.ok_or_else(|| {
        AppError::conflict("this Discord user is already registered")
            .with_context("reason", "discord_user_exists")
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    expected_revision: i64,
    #[serde(default, deserialize_with = "present")]
    name: Option<String>,
    #[serde(default, deserialize_with = "present")]
    color: Option<String>,
}

pub(super) async fn update(
    State(state): State<DashboardState>,
    Extension(origin): Extension<OriginRule>,
    Path(user_id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<Change>, JsonRejection>,
) -> AppResult<Response> {
    let owner = owner(&state, &origin, &headers).await?;
    let saved = change(&state, &user_id, body).await;
    Ok(owner.answer(saved.map(|user| Json(UserResponse { user }))))
}

async fn change(
    state: &DashboardState,
    user_id: &str,
    body: Result<Json<Change>, JsonRejection>,
) -> AppResult<DashboardUser> {
    let body = strict_body(body)?;
    let name = body.name.as_deref().map(named).transpose()?;
    let color = body.color.as_deref().map(colored).transpose()?;
    let expected = body.expected_revision;
    let edited = dashboard_users::edit(state.pool()?, user_id, expected, name, color).await;
    match edited.map_err(database_unavailable)? {
        Edit::Saved(user) => Ok(user),
        Edit::Missing => Err(not_found()),
        Edit::Conflict { current } => Err(AppError::conflict(
            "user revision conflict; reload before retrying",
        )
        .with_context("reason", "user_revision_conflict")
        .with_context("expected_revision", expected)
        .with_context("current_revision", current)),
    }
}
