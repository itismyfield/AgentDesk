use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{AppendHeaders, IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::AppState;
use super::request_actor::{
    cleared_session_cookie, cookie, dashboard_pool, same_origin, session_cookie, session_token,
    set_cookie, signed_in,
};
use super::respond::{database_unavailable, refusal, strict_body};
use crate::db::user_sessions::{self, Opened, PairingState, Redemption, Secret, UserSession};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::server::dashboard_auth::DashboardAccess;

const PAIRING_COOKIE: &str = "adk_pairing";
const PAIRING_SECONDS: u32 = 600;

pub(super) async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn configured_owner(state: &AppState) -> AppResult<u64> {
    state
        .config
        .discord
        .owner_id
        .filter(|id| *id != 0)
        .ok_or_else(|| {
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

fn session_body(user: Option<&UserSession>) -> Json<Value> {
    Json(json!({
        "authenticated": user.is_some(),
        "user": user.map(|user| json!({
            "id": user.user_id, "name": user.name, "role": user.role, "color": user.color,
        })),
        "expires_at": user.map(|user| user.expires_at),
    }))
}

pub(super) async fn show(State(state): State<AppState>, headers: HeaderMap) -> AppResult<Response> {
    let current = signed_in(&state, &headers).await?;
    Ok(match current.filter(|current| current.is_owner) {
        Some(current) => {
            let body = session_body(Some(&current.user));
            current.answer(body)
        }
        None => session_body(None).into_response(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenPairing {}

pub(super) async fn open_pairing(
    State(state): State<AppState>,
    Extension(access): Extension<DashboardAccess>,
    headers: HeaderMap,
    body: Result<Json<OpenPairing>, JsonRejection>,
) -> AppResult<Response> {
    let secure = same_origin(&access, &headers)?;
    strict_body(body)?;
    let owner = configured_owner(&state)?;
    let pool = dashboard_pool(&state)?;
    let held = cookie(&headers, PAIRING_COOKIE).map(user_sessions::hash);
    let binding = Secret::generate();
    let opened = user_sessions::open_pairing(
        pool,
        owner,
        held.as_deref(),
        &binding.hash,
        &browser(&headers),
    )
    .await;
    Ok(match opened.map_err(database_unavailable)? {
        Opened::Created(pairing) => {
            let cookie = set_cookie(PAIRING_COOKIE, &binding.token, PAIRING_SECONDS, secure)?;
            let body = Json(json!({ "pairing": pairing }));
            (StatusCode::CREATED, [(header::SET_COOKIE, cookie)], body).into_response()
        }
        Opened::Waiting(pairing) => Json(json!({ "pairing": pairing })).into_response(),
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
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(pairing_id): Path<String>,
) -> AppResult<Json<Value>> {
    let (id, binding) = bound(&headers, &pairing_id)?;
    let pool = dashboard_pool(&state)?;
    let pairing = user_sessions::pairing(pool, id, &binding)
        .await
        .map_err(database_unavailable)?
        .ok_or_else(browser_mismatch)?;
    Ok(Json(json!({ "pairing": pairing })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Redeem {
    pairing_id: String,
}

pub(super) async fn issue(
    State(state): State<AppState>,
    Extension(access): Extension<DashboardAccess>,
    headers: HeaderMap,
    body: Result<Json<Redeem>, JsonRejection>,
) -> AppResult<Response> {
    let secure = same_origin(&access, &headers)?;
    let body = strict_body(body)?;
    let (id, binding) = bound(&headers, &body.pairing_id)?;
    let owner = configured_owner(&state)?;
    let pool = dashboard_pool(&state)?;
    let session = Secret::generate();
    let redeemed =
        user_sessions::redeem(pool, (id, &binding), owner, (&session.hash, secure)).await;
    match redeemed.map_err(database_unavailable)? {
        Redemption::Issued => {}
        Redemption::BrowserMismatch => return Err(browser_mismatch()),
        Redemption::OwnerChanged => {
            return Err(refusal(
                StatusCode::FORBIDDEN,
                ErrorCode::Policy,
                "owner_required",
                "the owner changed after this pairing request",
            ));
        }
        Redemption::Unfinished(state) => return Err(unfinished(state)),
    }
    let user = user_sessions::session(pool, &session.hash)
        .await
        .map_err(database_unavailable)?;
    let cookies = AppendHeaders([
        (header::SET_COOKIE, session_cookie(&session.token, secure)?),
        (
            header::SET_COOKIE,
            set_cookie(PAIRING_COOKIE, "", 0, secure)?,
        ),
    ]);
    Ok((cookies, session_body(user.as_ref())).into_response())
}

fn unfinished(state: PairingState) -> AppError {
    let (status, code, reason, message) = match state {
        PairingState::Rejected => (
            StatusCode::FORBIDDEN,
            ErrorCode::Policy,
            "pairing_rejected",
            "the owner rejected this device",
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
            "the owner has not approved this device yet",
        ),
    };
    refusal(status, code, reason, message)
}

pub(super) async fn revoke(
    State(state): State<AppState>,
    Extension(access): Extension<DashboardAccess>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let secure = same_origin(&access, &headers)?;
    let pool = dashboard_pool(&state)?;
    if let Some(token) = session_token(&headers) {
        user_sessions::revoke(pool, &user_sessions::hash(token))
            .await
            .map_err(database_unavailable)?;
    }
    let cookie = cleared_session_cookie(secure)?;
    let body = Json(json!({ "revoked": true }));
    Ok(([(header::SET_COOKIE, cookie)], body).into_response())
}
