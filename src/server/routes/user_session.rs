use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{AppendHeaders, IntoResponse, Response};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::request_actor::{
    DashboardState, OriginRule, cleared_session_cookie, cookie, same_origin, session_cookie,
    session_token, set_cookie, signed_in,
};
use super::respond::{database_unavailable, refusal, strict_body};
use super::users;
use crate::db::user_sessions::{self, Opened, PairingState, Redemption, Secret, UserSession};
use crate::error::{AppError, AppResult, ErrorCode};

const PAIRING_COOKIE: &str = "adk_pairing";
const PAIRING_SECONDS: u32 = 600;

pub(super) fn configured_owner(state: &DashboardState) -> AppResult<u64> {
    state.owner.ok_or_else(|| {
        refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "owner_not_configured",
            "discord.owner_id is not configured",
        )
    })
}

fn browser(headers: &HeaderMap) -> String {
    let agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let named = |names: &[(&str, &'static str)], unknown| {
        let found = names.iter().find(|(token, _)| agent.contains(token));
        found.map_or(unknown, |(_, name)| *name)
    };
    let app = named(
        &[
            ("Edg", "Edge"),
            ("Firefox/", "Firefox"),
            ("FxiOS/", "Firefox"),
            ("Chrome/", "Chrome"),
            ("CriOS/", "Chrome"),
            ("Safari/", "Safari"),
        ],
        "알 수 없는 브라우저",
    );
    let system = named(
        &[
            ("iPhone", "iPhone"),
            ("iPad", "iPad"),
            ("Android", "Android"),
            ("Macintosh", "Mac"),
            ("Windows", "Windows"),
            ("Linux", "Linux"),
        ],
        "알 수 없는 기기",
    );
    format!("{app} · {system}")
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct BrowserUser<'a> {
    home_start_views: i16,
    id: &'a str,
    name: &'a str,
    role: &'a str,
    color: &'a str,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct UserSessionResponse<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    show_start: Option<bool>,
    authenticated: bool,
    user: Option<BrowserUser<'a>>,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct PairingResponse {
    pairing: user_sessions::Pairing,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct SessionRevokedResponse {
    revoked: bool,
}

fn session_body(user: Option<&UserSession>) -> Json<UserSessionResponse<'_>> {
    Json(UserSessionResponse {
        show_start: None,
        authenticated: user.is_some(),
        user: user.map(|user| BrowserUser {
            home_start_views: user.home_start_views,
            id: &user.user_id,
            name: &user.name,
            role: &user.role,
            color: &user.color,
        }),
        expires_at: user.map(|user| user.expires_at),
    })
}

pub(super) async fn start_card(
    State(state): State<DashboardState>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
) -> AppResult<Response> {
    same_origin(&origin, &headers)?;
    let Some(mut actor) = signed_in(&state, &headers)
        .await?
        .filter(|actor| actor.is_connected)
    else {
        return Ok(session_body(None).into_response());
    };
    let views = crate::db::dashboard_users::claim_start_card(state.pool()?, &actor.user.user_id)
        .await
        .map_err(database_unavailable)?;
    actor.user.home_start_views = views.unwrap_or(2);
    let mut body = session_body(Some(&actor.user));
    body.show_start = Some(views.is_some());
    let response = body.into_response();
    Ok(actor.answer(response))
}

pub(super) async fn show(
    State(state): State<DashboardState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let current = signed_in(&state, &headers).await?;
    Ok(match current.filter(|current| current.is_connected) {
        Some(current) => {
            let body = session_body(Some(&current.user)).into_response();
            current.answer(body)
        }
        None => session_body(None).into_response(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenPairing {
    user_id: Option<String>,
}

pub(super) async fn open_pairing(
    State(state): State<DashboardState>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
    body: Result<Json<OpenPairing>, JsonRejection>,
) -> AppResult<Response> {
    let secure = same_origin(&origin, &headers)?;
    let current = signed_in(&state, &headers).await?;
    let response = open(&state, &headers, secure, body).await;
    Ok(match current {
        Some(session) => session.answer(response),
        None => response?,
    })
}

async fn open(
    state: &DashboardState,
    headers: &HeaderMap,
    secure: bool,
    body: Result<Json<OpenPairing>, JsonRejection>,
) -> AppResult<Response> {
    let asked = strict_body(body)?;
    let owner = configured_owner(state)?;
    let pool = state.pool()?;
    let held = cookie(headers, PAIRING_COOKIE).map(user_sessions::hash);
    let binding = Secret::generate();
    let opened = user_sessions::open_pairing(
        pool,
        owner,
        asked.user_id.as_deref(),
        held.as_deref(),
        &binding.hash,
        &browser(headers),
    )
    .await;
    Ok(match opened.map_err(database_unavailable)? {
        Opened::Created(pairing) => {
            let cookie = set_cookie(PAIRING_COOKIE, &binding.token, PAIRING_SECONDS, secure)?;
            let body = Json(PairingResponse { pairing });
            (StatusCode::CREATED, [(header::SET_COOKIE, cookie)], body).into_response()
        }
        Opened::UnknownUser => return Err(users::not_found()),
        Opened::Waiting(pairing) => Json(PairingResponse { pairing }).into_response(),
        Opened::Limited { retry_after } => (
            [(header::RETRY_AFTER, retry_after.to_string())],
            refusal(
                StatusCode::TOO_MANY_REQUESTS,
                ErrorCode::Policy,
                "pairing_rate_limited",
                "too many device pairing requests; try again later",
            ),
        )
            .into_response(),
    })
}

fn browser_mismatch() -> AppError {
    refusal(
        StatusCode::FORBIDDEN,
        ErrorCode::Policy,
        "pairing_browser_mismatch",
        "this browser did not open the pairing request",
    )
}

fn bound(headers: &HeaderMap, pairing_id: &str) -> AppResult<(Uuid, String)> {
    let id = Uuid::try_parse(pairing_id).ok();
    let binding = cookie(headers, PAIRING_COOKIE).map(user_sessions::hash);
    id.zip(binding).ok_or_else(browser_mismatch)
}

pub(super) async fn pairing(
    State(state): State<DashboardState>,
    headers: HeaderMap,
    Path(pairing_id): Path<String>,
) -> AppResult<Json<PairingResponse>> {
    let (id, binding) = bound(&headers, &pairing_id)?;
    let pool = state.pool()?;
    let pairing = user_sessions::pairing(pool, id, &binding)
        .await
        .map_err(database_unavailable)?
        .ok_or_else(browser_mismatch)?;
    Ok(Json(PairingResponse { pairing }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Redeem {
    pairing_id: String,
}

pub(super) async fn issue(
    State(state): State<DashboardState>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
    body: Result<Json<Redeem>, JsonRejection>,
) -> AppResult<Response> {
    let secure = same_origin(&origin, &headers)?;
    let body = strict_body(body)?;
    let (id, binding) = bound(&headers, &body.pairing_id)?;
    let owner = configured_owner(&state)?;
    let pool = state.pool()?;
    let session = Secret::generate();
    let redeemed =
        user_sessions::redeem(pool, (id, &binding), owner, (&session.hash, secure)).await;
    let user = match redeemed.map_err(database_unavailable)? {
        Redemption::Issued(user) => user,
        Redemption::BrowserMismatch => return Err(browser_mismatch()),
        Redemption::OwnerChanged => {
            return Err(refusal(
                StatusCode::FORBIDDEN,
                ErrorCode::Policy,
                "owner_required",
                "the owner or this user's Discord account changed after this pairing request",
            ));
        }
        Redemption::Unfinished(state) => return Err(unfinished(state)),
    };
    let cookies = AppendHeaders([
        (header::SET_COOKIE, session_cookie(&session.token, secure)?),
        (
            header::SET_COOKIE,
            set_cookie(PAIRING_COOKIE, "", 0, secure)?,
        ),
    ]);
    Ok((cookies, session_body(Some(&user))).into_response())
}

fn unfinished(state: PairingState) -> AppError {
    let (status, code, reason, message) = match state {
        PairingState::Rejected => (
            StatusCode::FORBIDDEN,
            ErrorCode::Policy,
            "pairing_rejected",
            "the approver rejected this device",
        ),
        PairingState::Expired => (
            StatusCode::GONE,
            ErrorCode::Validation,
            "pairing_expired",
            "the pairing request expired",
        ),
        PairingState::Consumed => (
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "pairing_already_used",
            "the pairing request was already used",
        ),
        PairingState::Pending | PairingState::Approved => (
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            "pairing_pending",
            "this device is not approved yet",
        ),
    };
    refusal(status, code, reason, message)
}

pub(super) async fn revoke(
    State(state): State<DashboardState>,
    Extension(origin): Extension<OriginRule>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let secure = same_origin(&origin, &headers)?;
    let pool = state.pool()?;
    if let Some(token) = session_token(&headers) {
        user_sessions::revoke(pool, &user_sessions::hash(token))
            .await
            .map_err(database_unavailable)?;
    }
    let cookie = cleared_session_cookie(secure)?;
    let body = Json(SessionRevokedResponse { revoked: true });
    Ok(([(header::SET_COOKIE, cookie)], body).into_response())
}
