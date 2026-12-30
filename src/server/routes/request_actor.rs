use std::sync::Arc;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sqlx::PgPool;

use super::respond::{POOL_UNAVAILABLE, database_unavailable, refusal};
use crate::db::user_sessions::{self, UserSession};
use crate::error::{AppError, AppResult, ErrorCode};

const SESSION_COOKIE: &str = "adk_user_session";
const SESSION_SECONDS: u32 = 7_776_000;

#[derive(Clone)]
pub(super) struct DashboardState {
    pool: Option<PgPool>,
    pub owner: Option<u64>,
}

impl DashboardState {
    pub fn new(pool: Option<PgPool>, owner: Option<u64>) -> Self {
        let owner = owner.filter(|id| *id != 0);
        Self { pool, owner }
    }

    pub fn pool(&self) -> AppResult<&PgPool> {
        let pool = self.pool.as_ref();
        pool.ok_or_else(|| database_unavailable(POOL_UNAVAILABLE))
    }
}

type Origin = dyn Fn(&HeaderMap) -> Option<String> + Send + Sync;

#[derive(Clone)]
pub(super) struct OriginRule(Arc<Origin>);

impl OriginRule {
    pub fn new(rule: impl Fn(&HeaderMap) -> Option<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(rule))
    }
}

pub(super) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .find_map(|cookie| cookie.trim().strip_prefix(name)?.strip_prefix('='))
}

pub(super) fn set_cookie(
    name: &str,
    token: &str,
    max_age: u32,
    secure: bool,
) -> AppResult<HeaderValue> {
    let secure = if secure { "; Secure" } else { "" };
    let cookie =
        format!("{name}={token}; HttpOnly; SameSite=Strict; Path=/api; Max-Age={max_age}{secure}");
    let mut value = HeaderValue::from_str(&cookie)
        .map_err(|_| AppError::internal("cookie could not be written"))?;
    value.set_sensitive(true);
    Ok(value)
}

pub(super) fn session_cookie(token: &str, secure: bool) -> AppResult<HeaderValue> {
    set_cookie(SESSION_COOKIE, token, SESSION_SECONDS, secure)
}

pub(super) fn cleared_session_cookie(secure: bool) -> AppResult<HeaderValue> {
    set_cookie(SESSION_COOKIE, "", 0, secure)
}

pub(super) fn session_token(headers: &HeaderMap) -> Option<&str> {
    cookie(headers, SESSION_COOKIE)
}

pub(super) fn same_origin(rule: &OriginRule, headers: &HeaderMap) -> AppResult<bool> {
    let origin = (rule.0)(headers).ok_or_else(origin_mismatch)?;
    Ok(origin.starts_with("https://"))
}

pub(in crate::server) fn origin_mismatch() -> AppError {
    refusal(
        StatusCode::FORBIDDEN,
        ErrorCode::Policy,
        "origin_mismatch",
        "request origin does not match this host",
    )
}

pub(super) struct SignedIn {
    pub user: UserSession,
    pub is_owner: bool,
    pub is_connected: bool,
    reissued: Option<HeaderValue>,
}

impl SignedIn {
    async fn admitted(
        pool: &PgPool,
        state: &DashboardState,
        (token, mut user): (&str, UserSession),
    ) -> AppResult<Self> {
        let is_owner = user.role == "owner"
            && state
                .owner
                .is_some_and(|owner| owner.to_string() == user.discord_user_id);
        let is_connected = is_owner || user.role == "member";
        let mut reissued = None;
        if is_connected
            && user.renewal_due
            && let Some(expires_at) = user_sessions::renew(pool, &user_sessions::hash(token))
                .await
                .map_err(database_unavailable)?
        {
            user.expires_at = expires_at;
            reissued = Some(session_cookie(token, user.secure)?);
        }
        Ok(Self {
            user,
            is_owner,
            is_connected,
            reissued,
        })
    }

    pub fn answer(self, response: impl IntoResponse) -> Response {
        let mut response = response.into_response();
        if let Some(cookie) = self.reissued {
            response.headers_mut().append(header::SET_COOKIE, cookie);
        }
        response
    }
}

async fn presented<'a>(
    pool: &PgPool,
    headers: &'a HeaderMap,
) -> AppResult<Option<(&'a str, UserSession)>> {
    let Some(token) = session_token(headers) else {
        return Ok(None);
    };
    let session = user_sessions::session(pool, &user_sessions::hash(token)).await;
    Ok(session
        .map_err(database_unavailable)?
        .map(|user| (token, user)))
}

pub(super) async fn signed_in(
    state: &DashboardState,
    headers: &HeaderMap,
) -> AppResult<Option<SignedIn>> {
    let pool = state.pool()?;
    match presented(pool, headers).await? {
        Some(session) => SignedIn::admitted(pool, state, session).await.map(Some),
        None => Ok(None),
    }
}

pub(super) enum RequestActor {
    User(Box<SignedIn>),
    Agent(String),
}

pub(super) enum Unresolved {
    Required,
    Ambiguous,
    Failed(AppError),
}

impl From<AppError> for Unresolved {
    fn from(error: AppError) -> Self {
        Self::Failed(error)
    }
}

impl From<Unresolved> for AppError {
    fn from(unresolved: Unresolved) -> Self {
        match unresolved {
            Unresolved::Required => refusal(
                StatusCode::FORBIDDEN,
                ErrorCode::Policy,
                "actor_required",
                "a user session or a registered X-Agent-Id is required",
            ),
            Unresolved::Ambiguous => refusal(
                StatusCode::BAD_REQUEST,
                ErrorCode::Validation,
                "actor_ambiguous",
                "send either a user session or X-Agent-Id, not both",
            ),
            Unresolved::Failed(error) => error,
        }
    }
}

pub(super) async fn resolve(
    state: &DashboardState,
    headers: &HeaderMap,
) -> Result<RequestActor, Unresolved> {
    let pool = state.pool()?;
    let session = presented(pool, headers).await?;
    let claimed = headers
        .get("x-agent-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let agent = match claimed {
        Some(id) => crate::services::agents::query::agent_exists_pg(pool, id)
            .await
            .map_err(database_unavailable)?
            .then(|| id.to_string()),
        None => None,
    };
    match (session, agent) {
        (Some(_), Some(_)) => Err(Unresolved::Ambiguous),
        (Some(session), None) => {
            let user = SignedIn::admitted(pool, state, session).await?;
            Ok(RequestActor::User(Box::new(user)))
        }
        (None, Some(id)) => Ok(RequestActor::Agent(id)),
        (None, None) => Err(Unresolved::Required),
    }
}

pub(super) async fn require_owner(
    state: &DashboardState,
    headers: &HeaderMap,
) -> AppResult<SignedIn> {
    require_connected(state, headers, true).await
}

pub(super) async fn require_connected(
    state: &DashboardState,
    headers: &HeaderMap,
    owner_only: bool,
) -> AppResult<SignedIn> {
    let session_required = || {
        refusal(
            StatusCode::FORBIDDEN,
            ErrorCode::Policy,
            "user_session_required",
            "connect this device before making this change",
        )
    };
    match resolve(state, headers).await {
        Ok(RequestActor::User(user)) if user.is_owner || (!owner_only && user.is_connected) => {
            Ok(*user)
        }
        Ok(RequestActor::User(_)) => Err(refusal(
            StatusCode::FORBIDDEN,
            ErrorCode::Policy,
            "owner_required",
            "only the owner may make this change",
        )),
        Ok(RequestActor::Agent(agent_id)) => {
            tracing::warn!(%agent_id, "an agent tried to make an owner's change");
            Err(session_required())
        }
        Err(Unresolved::Required) => Err(session_required()),
        Err(unresolved) => Err(unresolved.into()),
    }
}
