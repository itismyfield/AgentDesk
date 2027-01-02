use std::sync::Arc;

use adk_mobile::services::mobile::device::{self, Refused, SignedRequest};
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::OriginalUri;
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;

use super::respond::{POOL_UNAVAILABLE, database_unavailable, refusal};
use crate::db::mobile_devices::{self, DeviceKey, DeviceState, MobileDevice};
use crate::db::user_sessions::{self, UserSession};
use crate::error::{AppError, AppResult, ErrorCode};

const SESSION_COOKIE: &str = "adk_user_session";
const SESSION_SECONDS: u32 = 7_776_000;
const FOREIGN_CREDENTIALS: [&str; 4] = ["authorization", "cookie", "x-agent-id", "x-channel-id"];

#[derive(Clone)]
pub(in crate::server) struct DashboardState {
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

pub(super) fn same_origin<'a>(
    rule: &OriginRule,
    presented: impl Into<Presented<'a>>,
) -> AppResult<bool> {
    let presented = presented.into();
    if presented.device.is_some() {
        return Ok(false);
    }
    let origin = (rule.0)(presented.headers).ok_or_else(origin_mismatch)?;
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

pub(in crate::server) struct SignedIn {
    pub user: UserSession,
    pub is_owner: bool,
    pub is_connected: bool,
    reissued: Option<HeaderValue>,
}

fn owns(state: &DashboardState, user: &UserSession) -> bool {
    user.role == "owner"
        && state
            .owner
            .is_some_and(|owner| owner.to_string() == user.discord_user_id)
}

impl SignedIn {
    async fn admitted(
        pool: &PgPool,
        state: &DashboardState,
        (token, mut user): (&str, UserSession),
    ) -> AppResult<Self> {
        let is_owner = owns(state, &user);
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

#[derive(Clone, Copy)]
pub(super) struct Presented<'a> {
    pub headers: &'a HeaderMap,
    pub device: Option<DeviceUser>,
}

impl<'a> Presented<'a> {
    pub fn new(headers: &'a HeaderMap, device: Option<axum::Extension<DeviceUser>>) -> Self {
        Self {
            headers,
            device: device.map(|axum::Extension(device)| device),
        }
    }
}

impl<'a> From<&'a HeaderMap> for Presented<'a> {
    fn from(headers: &'a HeaderMap) -> Self {
        Self {
            headers,
            device: None,
        }
    }
}

pub(super) async fn signed_in<'a>(
    state: &DashboardState,
    presented: impl Into<Presented<'a>>,
) -> AppResult<Option<SignedIn>> {
    let presented = presented.into();
    if let Some(device) = presented.device {
        return device_user(state, device).await;
    }
    let pool = state.pool()?;
    match self::presented(pool, presented.headers).await? {
        Some(session) => SignedIn::admitted(pool, state, session).await.map(Some),
        None => Ok(None),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) struct DeviceUser(pub Uuid);

pub(in crate::server) async fn device_user(
    state: &DashboardState,
    device: DeviceUser,
) -> AppResult<Option<SignedIn>> {
    let user = mobile_devices::user(state.pool()?, device.0).await;
    let user = user.map_err(database_unavailable)?;
    Ok(user.filter(|user| owns(state, user)).map(|user| SignedIn {
        user,
        is_owner: true,
        is_connected: true,
        reissued: None,
    }))
}

pub(super) struct Signature {
    pub origin: String,
    pub key: String,
    pub body: Bytes,
    pub now: i64,
    proof_id: Uuid,
}

fn unauthorized(reason: &str, message: &str) -> AppError {
    refusal(StatusCode::UNAUTHORIZED, ErrorCode::Policy, reason, message)
}

impl Signature {
    pub async fn read(
        origin: Option<&str>,
        parts: &Parts,
        body: Body,
        limit: usize,
    ) -> AppResult<Self> {
        let origin = origin.ok_or_else(|| {
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::Config,
                "mobile_not_open",
                "mobile.public_origin is not configured",
            )
        })?;
        if FOREIGN_CREDENTIALS
            .iter()
            .any(|name| parts.headers.contains_key(*name))
        {
            return Err(refusal(
                StatusCode::FORBIDDEN,
                ErrorCode::Policy,
                "agent_request",
                "a device request carries only its own signature",
            ));
        }
        let body = to_bytes(body, limit).await.map_err(|_| {
            refusal(
                StatusCode::BAD_REQUEST,
                ErrorCode::Validation,
                "invalid_request",
                &format!("the body is unreadable or larger than {} KB", limit / 1024),
            )
        })?;
        let uri = parts
            .extensions
            .get::<OriginalUri>()
            .map_or(&parts.uri, |uri| &uri.0);
        let target = uri.path_and_query().map_or("", |target| target.as_str());
        let mut proofs = parts.headers.get_all("dpop").iter();
        let proof = match (proofs.next(), proofs.next()) {
            (Some(proof), None) => proof.to_str().ok(),
            _ => None,
        };
        let now = Utc::now().timestamp();
        let request = SignedRequest {
            method: parts.method.as_str(),
            url: &format!("{origin}{target}"),
            body: &body,
        };
        let verified = proof
            .ok_or(Refused::Invalid)
            .and_then(|proof| device::verify_request(proof, &request, now));
        let proof = verified.map_err(|refused| match refused {
            Refused::Invalid => unauthorized("invalid_proof", "the request signature is not valid"),
            Refused::ClockSkew => {
                unauthorized("clock_skew", "the signature time is too far from now")
                    .with_context("server_time", now)
            }
            Refused::BodyMismatch => {
                unauthorized("body_mismatch", "the body differs from the signed one")
            }
        })?;
        Ok(Self {
            origin: origin.to_string(),
            key: proof.key_thumbprint,
            body,
            now,
            proof_id: proof.proof_id,
        })
    }

    pub async fn spend(&self, pool: &PgPool) -> AppResult<()> {
        let first = mobile_devices::first_use(pool, &self.key, self.proof_id).await;
        match first.map_err(database_unavailable)? {
            true => Ok(()),
            false => Err(unauthorized(
                "proof_reused",
                "this signature was already used",
            )),
        }
    }

    pub async fn admitted(&self, pool: &PgPool, owner: u64) -> Result<MobileDevice, Response> {
        let found = mobile_devices::find(pool, owner, DeviceKey::Own(&self.key)).await;
        let device = found
            .map_err(database_unavailable)
            .and_then(|found| {
                connected(found.ok_or_else(|| {
                    unauthorized("device_unknown", "this key does not belong to a device")
                })?)
            })
            .map_err(IntoResponse::into_response)?;
        let busy = mobile_devices::busy_for(pool, &self.key).await;
        if let Some(wait) = busy.map_err(|error| database_unavailable(error).into_response())? {
            return Err(rate_limited(wait));
        }
        self.spend(pool)
            .await
            .map_err(IntoResponse::into_response)?;
        Ok(device)
    }

    pub async fn device(&self, pool: &PgPool, owner: u64) -> Result<MobileDevice, Response> {
        let device = self.admitted(pool, owner).await?;
        let renewed = mobile_devices::renewed(pool, device).await;
        renewed.map_err(|error| database_unavailable(error).into_response())
    }
}

pub(super) fn connected(device: MobileDevice) -> AppResult<MobileDevice> {
    match device.state {
        DeviceState::Connected => Ok(device),
        DeviceState::Revoked => Err(unauthorized("device_revoked", "this device was revoked")),
        DeviceState::Expired => Err(unauthorized(
            "device_expired",
            "this device was not used for 90 days",
        )),
    }
}

fn rate_limited(wait: i64) -> Response {
    let refused = refusal(
        StatusCode::TOO_MANY_REQUESTS,
        ErrorCode::Policy,
        "device_rate_limited",
        "too many requests from this device; try again later",
    );
    ([(header::RETRY_AFTER, wait.to_string())], refused).into_response()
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

pub(super) async fn resolve<'a>(
    state: &DashboardState,
    presented: impl Into<Presented<'a>>,
) -> Result<RequestActor, Unresolved> {
    let presented = presented.into();
    let pool = state.pool()?;
    let session = self::presented(pool, presented.headers).await?;
    let claimed = presented
        .headers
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
    if let Some(device) = presented.device {
        if session.is_some() || agent.is_some() || claimed.is_some() {
            return Err(Unresolved::Ambiguous);
        }
        return match device_user(state, device).await? {
            Some(user) => Ok(RequestActor::User(Box::new(user))),
            None => Err(Unresolved::Required),
        };
    }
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

pub(super) async fn require_owner<'a>(
    state: &DashboardState,
    presented: impl Into<Presented<'a>>,
) -> AppResult<SignedIn> {
    require_connected(state, presented, true).await
}

pub(super) async fn require_connected<'a>(
    state: &DashboardState,
    presented: impl Into<Presented<'a>>,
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
    match resolve(state, presented).await {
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
