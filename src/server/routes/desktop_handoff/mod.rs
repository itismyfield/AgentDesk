mod driver;
mod resume;
mod store;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, FromRequestParts, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use rand::{RngCore, rngs::OsRng};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::agents_turn_target::resolve_agent_turn_target;
use super::auth::{HumanInputCaller, is_tailnet_peer};
use super::{ApiRouter, AppState, protected_api_domain};
use crate::services::cluster::session_routing::resolve_worker_api_base_url;
use store::{FrameKey, Missing, Phase, Resume, ResumeTarget, Session, Sessions};

const COOKIE: &str = "handoff_viewer";
const CLOSED_MESSAGE: &str =
    "서버가 재시작돼 이 링크가 닫혔어요. 아이메시지로 \"다시\"라고 보내면 새 링크를 보내 드려요";

#[derive(Clone)]
pub(in crate::server) struct Surface {
    pub dashboard_served: bool,
    sessions: Arc<Sessions>,
}

impl Surface {
    pub fn new(dashboard_served: bool) -> Self {
        Self {
            dashboard_served,
            sessions: Arc::default(),
        }
    }
}

#[derive(Clone, Copy)]
struct Clock(Option<DateTime<Utc>>);

impl Clock {
    fn now(self) -> DateTime<Utc> {
        self.0.unwrap_or_else(Utc::now)
    }
}

impl FromRequestParts<AppState> for Clock {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &AppState) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<DateTime<Utc>>().copied()))
    }
}

pub(super) fn router(state: AppState) -> ApiRouter {
    protected_api_domain(Router::new().route("/handoffs", post(create)), state)
        .merge(
            Router::new()
                .route("/handoffs/{id}/frame", get(frame))
                .route("/handoffs/{id}/{action}", post(viewer_post)),
        )
        .layer(middleware::map_response(no_store))
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

fn direct_peer(headers: &HeaderMap, peer: Option<SocketAddr>) -> bool {
    !headers.contains_key(header::FORWARDED)
        && !headers.contains_key("x-forwarded-for")
        && (peer.is_some_and(|addr| addr.ip().to_canonical().is_loopback())
            || is_tailnet_peer(peer))
}

fn peer(parts: &axum::http::Extensions) -> Option<SocketAddr> {
    parts.get::<ConnectInfo<SocketAddr>>().map(|info| info.0)
}

struct ViewerPeer;

impl FromRequestParts<AppState> for ViewerPeer {
    type Rejection = HandoffError;

    async fn from_request_parts(parts: &mut Parts, _: &AppState) -> Result<Self, HandoffError> {
        if !direct_peer(&parts.headers, peer(&parts.extensions)) {
            return Err(HandoffError::Forbidden);
        }
        Ok(Self)
    }
}

struct CreateCaller;

impl FromRequestParts<AppState> for CreateCaller {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let socket = peer(&parts.extensions);
        if !direct_peer(&parts.headers, socket)
            || !socket.is_some_and(|addr| addr.ip().to_canonical().is_loopback())
            || [
                "origin",
                "referer",
                "sec-fetch-site",
                "sec-fetch-mode",
                "sec-fetch-dest",
            ]
            .iter()
            .any(|header| parts.headers.contains_key(*header))
        {
            return Err(HandoffError::Forbidden.into_response());
        }
        HumanInputCaller::from_request_parts(parts, state).await?;
        Ok(Self)
    }
}

pub(in crate::server) async fn page_gate(
    Extension(surface): Extension<Surface>,
    request: Request,
    next: Next,
) -> Response {
    let Some(id) = request
        .uri()
        .path()
        .strip_prefix("/handoff/")
        .filter(|id| !id.is_empty() && !id.contains('/'))
    else {
        return next.run(request).await;
    };
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return next.run(request).await;
    }
    if !direct_peer(request.headers(), peer(request.extensions())) {
        return no_store(HandoffError::Forbidden.into_response()).await;
    }
    let clock = Clock(request.extensions().get::<DateTime<Utc>>().copied());
    let message = match page_state(&surface, id, clock).await {
        Ok(()) => return no_store(next.run(request).await).await,
        Err(HandoffError::Expired) => "이 링크가 만료됐어요.",
        Err(HandoffError::Inactive) => "이 링크가 닫혔어요.",
        Err(_) => CLOSED_MESSAGE,
    };
    no_store((StatusCode::GONE, message).into_response()).await
}

async fn page_state(surface: &Surface, id: &str, clock: Clock) -> Result<(), HandoffError> {
    if !surface.dashboard_served {
        return Err(HandoffError::Closed);
    }
    let hash = secret_hash(id).ok_or(HandoffError::Closed)?;
    let session = surface.sessions.lookup(&hash, clock.now()).await?;
    if session.expires_at <= clock.now() {
        return Err(HandoffError::Expired);
    }
    match session.phase {
        Phase::Open | Phase::Used(_) => Ok(()),
        _ => Err(HandoffError::Inactive),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    agent_id: String,
    channel_id: Option<String>,
    provider: Option<String>,
    pid: i32,
    window_id: u64,
    resume_prompt: String,
}

async fn create(
    _: CreateCaller,
    State(state): State<AppState>,
    surface: Option<Extension<Surface>>,
    clock: Clock,
    body: Result<Json<Create>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, HandoffError> {
    let Some(Extension(surface)) = surface.filter(|surface| surface.dashboard_served) else {
        return Err(HandoffError::NotServing);
    };
    let base = link_origin(&state).ok_or(HandoffError::NotServing)?;
    let Json(body) = body.map_err(|_| HandoffError::BadRequest)?;
    if body.pid <= 0
        || body.window_id == 0
        || body.resume_prompt.trim().is_empty()
        || body.resume_prompt.len() > 8192
        || body.agent_id.is_empty()
    {
        return Err(HandoffError::BadRequest);
    }
    let bin = state
        .config
        .desktop_handoff
        .driver()
        .ok_or(HandoffError::Unavailable)?;
    let author = state
        .config
        .discord
        .owner_id
        .filter(|id| *id != 0)
        .ok_or(HandoffError::Unavailable)?;
    let pool = state.pg_pool_ref().ok_or(HandoffError::Unavailable)?;
    let target = match resolve_agent_turn_target(
        pool,
        state.health_registry.as_deref(),
        &body.agent_id,
        body.provider.as_deref(),
        body.channel_id.as_deref(),
    )
    .await
    {
        Ok(target) => target,
        Err(error) => return Ok(error.into_response()),
    };
    if target.channel_id == 0 || state.health_registry.is_none() {
        return Err(HandoffError::Unavailable);
    }
    let window = driver::Window {
        pid: body.pid,
        window_id: body.window_id,
    };
    let (title, direct_only) = window.inspect(&bin).await?;
    let (id, hash) = new_secret()?;
    let channel = target.channel_id;
    let resume = ResumeTarget {
        target,
        author,
        text: format!(
            "[도움 요청 · 완료] {title}\n화면을 다시 확인하고 이어서 진행해 주세요.\n{}",
            body.resume_prompt
        ),
    };
    let now = clock.now();
    let session = Session::new(&hash, bin, window, direct_only, resume, now);
    let expires_at = session.expires_at;
    detached(async move {
        surface.sessions.insert(hash, channel, session, now).await;
        Ok((StatusCode::CREATED, Json(json!({
            "url": format!("{}/handoff/{id}", base.as_str().trim_end_matches('/')), "expires_at": expires_at,
        }))).into_response())
    }).await
}

fn link_origin(state: &AppState) -> Option<reqwest::Url> {
    if !state.config.cluster.runtime_profile.modules().dashboard
        || super::is_loopback_host(&super::resolve_secure_bind_host(&state.config).0)
    {
        return None;
    }
    let url = reqwest::Url::parse(&resolve_worker_api_base_url(&state.config.cluster)?).ok()?;
    let host = url.host_str()?;
    (matches!(url.scheme(), "http" | "https")
        && !super::is_loopback_host(host)
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tap {
    u: f64,
    v: f64,
    frame_seq: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Text {
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Key {
    key: String,
}

enum Action {
    Claim,
    Frame,
    Tap(Tap),
    Type(String),
    Key(String),
    Done,
}

async fn viewer_post(
    _: ViewerPeer,
    State(state): State<AppState>,
    Path((id, action)): Path<(String, String)>,
    surface: Option<Extension<Surface>>,
    clock: Clock,
    headers: HeaderMap,
    body: Result<Option<Json<Value>>, axum::extract::rejection::JsonRejection>,
) -> Result<Response, HandoffError> {
    let body = body
        .map_err(|_| HandoffError::BadRequest)?
        .map_or_else(|| json!({}), |Json(value)| value);
    let invalid = |_| HandoffError::BadRequest;
    let action = match action.as_str() {
        "claim" => {
            let Empty {} = serde_json::from_value(body).map_err(invalid)?;
            Action::Claim
        }
        "tap" => Action::Tap(serde_json::from_value(body).map_err(invalid)?),
        "type" => Action::Type(serde_json::from_value::<Text>(body).map_err(invalid)?.text),
        "key" => Action::Key(serde_json::from_value::<Key>(body).map_err(invalid)?.key),
        "done" => {
            let Empty {} = serde_json::from_value(body).map_err(invalid)?;
            Action::Done
        }
        _ => return Ok(StatusCode::NOT_FOUND.into_response()),
    };
    run(state, surface, clock, headers, id, action).await
}

async fn frame(
    _: ViewerPeer,
    State(state): State<AppState>,
    Path(id): Path<String>,
    surface: Option<Extension<Surface>>,
    clock: Clock,
    headers: HeaderMap,
) -> Result<Response, HandoffError> {
    run(state, surface, clock, headers, id, Action::Frame).await
}

async fn run(
    state: AppState,
    surface: Option<Extension<Surface>>,
    clock: Clock,
    headers: HeaderMap,
    id: String,
    action: Action,
) -> Result<Response, HandoffError> {
    let Extension(surface) = surface.ok_or(HandoffError::Closed)?;
    let hash = secret_hash(&id).ok_or(HandoffError::Closed)?;
    let viewer = cookie_hash(&headers);
    detached(async move {
        let mut session = surface.sessions.lookup(&hash, clock.now()).await?;
        if session.expires_at <= clock.now() {
            session.phase = Phase::Closed;
            session.end_driver().await;
            return Err(HandoffError::Expired);
        }
        if let (Action::Claim, Phase::Open) = (&action, &session.phase) {
            let (token, hash) = new_secret()?;
            let mut cookie =
                format!("{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/api/handoffs/{id}");
            if link_origin(&state).is_some_and(|url| url.scheme() == "https") {
                cookie.push_str("; Secure");
            }
            session.phase = Phase::Used(hash);
            return Ok(([(header::SET_COOKIE, cookie)], Json(json!({"ok": true}))).into_response());
        }
        match &session.phase {
            Phase::Used(expected) if viewer_matches(expected, viewer.as_deref()) => {}
            Phase::Done {
                viewer: expected,
                resume,
            } if matches!(action, Action::Done) && viewer_matches(expected, viewer.as_deref()) => {
                return Ok(resume_response(*resume));
            }
            _ => return Err(HandoffError::Inactive),
        }
        match action {
            Action::Claim => Ok(Json(json!({"ok": true})).into_response()),
            Action::Done => {
                let target = session.resume.take().ok_or(HandoffError::Unavailable)?;
                session.phase = Phase::Done {
                    viewer: viewer.ok_or(HandoffError::Closed)?,
                    resume: Resume::Failed("interrupted"),
                };
                session.end_driver().await;
                let result = resume::deliver(state.health_registry.as_deref(), target).await;
                if let Phase::Done { resume, .. } = &mut session.phase {
                    *resume = result;
                }
                Ok(resume_response(result))
            }
            Action::Frame => capture(&mut session, StatusCode::OK).await,
            action => input(&mut session, action).await,
        }
    })
    .await
}

fn viewer_matches(expected: &str, viewer: Option<&str>) -> bool {
    viewer.is_some_and(|viewer| crate::utils::auth::constant_time_token_eq(expected, viewer))
}

async fn input(session: &mut Session, action: Action) -> Result<Response, HandoffError> {
    if session.direct_only {
        return Err(HandoffError::DirectOnly);
    }
    let (tool, payload) = match action {
        Action::Tap(tap) => {
            if !(0.0..=1.0).contains(&tap.u) || !(0.0..=1.0).contains(&tap.v) {
                return Err(HandoffError::BadRequest);
            }
            let Some(key) = session.frame.filter(|key| key.seq == tap.frame_seq) else {
                return capture(session, StatusCode::CONFLICT).await;
            };
            let pixel =
                |point: f64, size: u32| ((point * f64::from(size)).floor() as u32).min(size - 1);
            (
                "click",
                json!({"x": pixel(tap.u, key.width), "y": pixel(tap.v, key.height)}),
            )
        }
        Action::Type(text) if !text.is_empty() && text.len() <= 4096 => {
            ("type_text", json!({"text": text}))
        }
        Action::Key(key)
            if [
                "Return", "Delete", "Tab", "Escape", "Up", "Down", "Left", "Right",
            ]
            .contains(&key.as_str()) =>
        {
            ("press_key", json!({"key": key}))
        }
        _ => return Err(HandoffError::BadRequest),
    };
    session.frame = None;
    session.driver_started = true;
    match session
        .window
        .input(&session.driver_bin, &session.driver_session, tool, payload)
        .await
    {
        Ok(()) => {}
        Err(driver::DriverError::DirectOnly) => {
            session.direct_only = true;
            return Err(HandoffError::DirectOnly);
        }
        Err(driver::DriverError::StaleFrame) => {
            return capture(session, StatusCode::CONFLICT).await;
        }
        Err(error) => return Err(error.into()),
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    capture(session, StatusCode::OK).await
}

async fn capture(session: &mut Session, status: StatusCode) -> Result<Response, HandoffError> {
    session.frame = None;
    session.driver_started = true;
    let frame = session
        .window
        .capture(&session.driver_bin, &session.driver_session)
        .await?;
    session.seq += 1;
    session.frame = Some(FrameKey {
        seq: session.seq,
        width: frame.width,
        height: frame.height,
    });
    Ok((
        status,
        [
            ("content-type", "image/png".to_owned()),
            ("x-frame-seq", session.seq.to_string()),
            ("x-px-w", frame.width.to_string()),
            ("x-px-h", frame.height.to_string()),
            ("x-direct-only", session.direct_only.to_string()),
        ],
        frame.png,
    )
        .into_response())
}

async fn detached(
    operation: impl Future<Output = Result<Response, HandoffError>> + Send + 'static,
) -> Result<Response, HandoffError> {
    #[cfg(test)]
    let operation = {
        use super::agents_turn_deliver::DELIVERY_PROBE_FOR_TEST;
        let probe = DELIVERY_PROBE_FOR_TEST.try_with(Clone::clone).ok();
        async move {
            match probe {
                Some(probe) => DELIVERY_PROBE_FOR_TEST.scope(probe, operation).await,
                None => operation.await,
            }
        }
    };
    tokio::spawn(operation)
        .await
        .map_err(|_| HandoffError::Unavailable)?
}

fn new_secret() -> Result<(String, String), HandoffError> {
    let mut bytes = [0; 16];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| HandoffError::Unavailable)?;
    Ok((
        URL_SAFE_NO_PAD.encode(bytes),
        format!("{:x}", Sha256::digest(bytes)),
    ))
}

fn secret_hash(secret: &str) -> Option<String> {
    if secret.len() != 22 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(secret).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

fn cookie_hash(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .find_map(|cookie| {
            cookie
                .trim()
                .strip_prefix("handoff_viewer=")
                .and_then(secret_hash)
        })
}

fn resume_response(result: Resume) -> Response {
    let payload = match result {
        Resume::Delivered => json!({"ok": true, "resume_status": "delivered"}),
        Resume::Failed(error) => {
            json!({"ok": true, "resume_status": "failed", "resume_error": error})
        }
    };
    Json(payload).into_response()
}

enum HandoffError {
    Forbidden,
    BadRequest,
    Closed,
    Inactive,
    Expired,
    NotServing,
    Unavailable,
    WindowClosed,
    DirectOnly,
    StaleFrame,
}

impl From<Missing> for HandoffError {
    fn from(value: Missing) -> Self {
        match value {
            Missing::Unknown => Self::Closed,
            Missing::Expired => Self::Expired,
        }
    }
}

impl From<driver::DriverError> for HandoffError {
    fn from(value: driver::DriverError) -> Self {
        match value {
            driver::DriverError::Unavailable => Self::Unavailable,
            driver::DriverError::WindowClosed => Self::WindowClosed,
            driver::DriverError::DirectOnly => Self::DirectOnly,
            driver::DriverError::StaleFrame => Self::StaleFrame,
        }
    }
}

impl IntoResponse for HandoffError {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Self::Forbidden => (StatusCode::FORBIDDEN, "handoff_peer_forbidden"),
            Self::BadRequest => (StatusCode::BAD_REQUEST, "invalid_handoff_request"),
            Self::Closed => {
                return (
                    StatusCode::GONE,
                    Json(json!({"error": "handoff_closed", "message": CLOSED_MESSAGE})),
                )
                    .into_response();
            }
            Self::Inactive => (StatusCode::GONE, "handoff_inactive"),
            Self::Expired => (StatusCode::GONE, "handoff_expired"),
            Self::NotServing => (StatusCode::SERVICE_UNAVAILABLE, "handoff_node_not_serving"),
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "handoff_unavailable"),
            Self::WindowClosed => (StatusCode::CONFLICT, "window_closed"),
            Self::DirectOnly => (StatusCode::FORBIDDEN, "direct_only"),
            Self::StaleFrame => (StatusCode::CONFLICT, "stale_frame"),
        };
        (status, Json(json!({"error": error}))).into_response()
    }
}
