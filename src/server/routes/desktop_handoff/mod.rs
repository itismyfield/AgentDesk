mod capture;
mod card;
mod driver;
mod error;
mod store;
#[cfg(test)]
pub(super) mod tests;

use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::agents_turn_deliver::{deliver_turn_input, resume_status};
use super::agents_turn_target::resolve_agent_turn_target;
use super::auth::{HumanInputCaller, is_tailnet_peer};
use super::respond::present;
use super::{ApiRouter, AppState, protected_api_domain};
use crate::db::postgres::shared_config;
use crate::services::cluster::session_routing::resolve_worker_api_base_url;
use crate::services::routines::store::ScreenWaitRef;
use error::HandoffError;
use store::{ResumeTarget, Session, Sessions};
use tokio::sync::{OwnedMutexGuard, oneshot};
use tokio::time::Instant;

const KEYS: [&str; 8] = [
    "Return", "Delete", "Tab", "Escape", "Up", "Down", "Left", "Right",
];

pub(super) fn router(state: AppState, driver_bin: PathBuf) -> ApiRouter {
    router_with_capture(
        state,
        driver_bin,
        Arc::new(capture::ScreenCaptureKit),
        crate::config::runtime_root(),
        std::env::var_os("AGENTDESK_DEPLOY_LOCK_FILE")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from),
    )
}

fn router_with_capture(
    state: AppState,
    driver_bin: PathBuf,
    backend: Arc<dyn capture::CaptureBackend>,
    creation_root: Option<PathBuf>,
    deploy_lock: Option<PathBuf>,
) -> ApiRouter {
    card::recover(state.health_registry.as_deref(), creation_root.as_deref());
    protected_api_domain(
        Router::new().route("/handoffs", post(create).get(active)),
        state,
    )
    .merge(
        Router::new()
            .route("/handoff/{id}/screen", get(frame))
            .route("/handoff/{id}/stream", get(stream))
            .route("/handoff/{id}/input", post(input))
            .route("/handoff/{id}/done", post(done)),
    )
    .layer(Extension(Sessions {
        driver_bin: Arc::new(driver_bin),
        creation_root,
        deploy_lock,
        backend,
        entries: Arc::default(),
    }))
    .layer(axum::middleware::map_response(
        |mut response: Response| async {
            let headers = response.headers_mut();
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            headers.insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            );
            response
        },
    ))
}

fn check_peer(
    headers: &HeaderMap,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    creator: bool,
) -> Result<(), HandoffError> {
    let forwarded =
        headers.contains_key(header::FORWARDED) || headers.contains_key("x-forwarded-for");
    let browser = headers.keys().any(|name| {
        [header::ORIGIN, header::REFERER].contains(name) || name.as_str().starts_with("sec-fetch-")
    });
    let loopback = |peer: SocketAddr| peer.ip().to_canonical().is_loopback();
    peer.map(|Extension(ConnectInfo(peer))| peer)
        .filter(|peer| match creator {
            true => !browser && loopback(*peer),
            false => loopback(*peer) || is_tailnet_peer(Some(*peer)),
        })
        .filter(|_| !forwarded)
        .map(drop)
        .ok_or(HandoffError::Forbidden)
}

fn viewer(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .find_map(|cookie| {
            cookie
                .trim()
                .strip_prefix("handoff_viewer=")
                .and_then(secret_hash)
        })
}

async fn open(
    sessions: &Sessions,
    id: &str,
    headers: &HeaderMap,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    claim: bool,
) -> Result<(String, OwnedMutexGuard<Session>), HandoffError> {
    check_peer(headers, peer, false)?;
    let hash = secret_hash(id).ok_or(HandoffError::Closed)?;
    let session = sessions.lock(&hash).await.ok_or(HandoffError::Closed)?;
    match (&session.viewer, viewer(headers)) {
        (None, _) if claim => Ok((hash, session)),
        (Some(expected), Some(presented))
            if crate::utils::auth::constant_time_token_eq(expected, &presented) =>
        {
            Ok((hash, session))
        }
        _ => Err(HandoffError::Closed),
    }
}

fn marker_present(path: &FsPath) -> Result<bool, HandoffError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(HandoffError::Restarting),
    }
}

fn deployment_open(
    root: &FsPath,
    configured_lock: Option<&FsPath>,
) -> Result<Option<std::fs::File>, HandoffError> {
    use crate::services::discord::restart_terminal_proof::{
        RestartTerminalProof, file_nonce, terminal_proof,
    };
    let pending = root.join("restart_pending");
    if marker_present(&pending)?
        && !(std::fs::symlink_metadata(&pending)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 65536)
            && file_nonce(&pending).is_some_and(|nonce| {
                terminal_proof(root, &nonce) == RestartTerminalProof::Cancelled
            }))
    {
        return Err(HandoffError::Restarting);
    }
    let default_lock = root.join("runtime/deploy-release.lock");
    let path = configured_lock.unwrap_or(&default_lock);
    let mut directory = path.as_os_str().to_os_string();
    directory.push(".d");
    if marker_present(FsPath::new(&directory))? {
        return Err(HandoffError::Restarting);
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    match options.open(path) {
        Ok(file)
            if file.metadata().is_ok_and(|metadata| metadata.is_file())
                && file.try_lock_shared().is_ok() =>
        {
            Ok(Some(file))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(HandoffError::Restarting),
    }
}

async fn permit_creation(
    state: &AppState,
    sessions: &Sessions,
) -> Result<Option<std::fs::File>, HandoffError> {
    if let Some(registry) = state.health_registry.as_ref()
        && registry.restart_in_progress().await
    {
        return Err(HandoffError::Restarting);
    }
    deployment_open(
        sessions
            .creation_root
            .as_deref()
            .ok_or(HandoffError::Restarting)?,
        sessions.deploy_lock.as_deref(),
    )
}

pub(crate) fn handoff_reason<'a>(
    tried: Option<&str>,
    blocked: Option<&'a str>,
    human: Option<&str>,
) -> Result<&'a str, &'static str> {
    match (tried.map(str::trim), blocked.map(str::trim), human) {
        (None, None, Some("payment")) => Ok("직접 결제 승인이 필요해요."),
        (None, None, Some("verification")) => Ok("본인 인증이 필요해요."),
        (None, None, Some("terms")) => Ok("약관을 직접 확인해 주세요."),
        (None, None, Some("password")) => Ok("비밀번호를 직접 입력해 주세요."),
        (None, None, Some("captcha")) => Ok("사람인지 확인해 주세요."),
        (None, None, Some("trust")) => Ok("폴더 신뢰 여부를 직접 결정해 주세요."),
        (Some(method), Some(reason), None)
            if !method.is_empty()
                && !reason.is_empty()
                && reason.chars().count() <= 100
                && !reason.contains(char::is_control)
                && !reason.contains(['\u{2028}', '\u{2029}']) =>
        {
            Ok(reason)
        }
        _ => Err(
            "직접 시도한 방법(tried)과 막힌 이유(blocked, 한 줄 100자 이내)를 적거나 human_only(payment, verification, terms, password, captcha, trust) 중 하나만 고르세요.",
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    agent_id: String,
    channel_id: Option<String>,
    provider: Option<String>,
    task: Option<String>,
    tried: Option<String>,
    blocked: Option<String>,
    human_only: Option<String>,
    #[serde(default)]
    no_thumbnail: bool,
    pid: i32,
    window_id: u64,
    #[serde(default, deserialize_with = "present")]
    resume_prompt: Option<String>,
    #[serde(default, deserialize_with = "present")]
    routine_wait: Option<ScreenWaitRef>,
}

async fn create(
    caller: HumanInputCaller,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    State(state): State<AppState>,
    Extension(sessions): Extension<Sessions>,
    body: Result<Json<Create>, JsonRejection>,
) -> Result<Response, HandoffError> {
    check_peer(&headers, peer, true)?;
    drop(permit_creation(&state, &sessions).await?);
    let base = link_origin(&state).ok_or(HandoffError::NodeNotServing)?;
    let Json(body) = body.map_err(|_| HandoffError::BadRequest)?;
    let reason = handoff_reason(
        body.tried.as_deref(),
        body.blocked.as_deref(),
        body.human_only.as_deref(),
    )
    .map_err(HandoffError::Reason)?;
    let mut request = None;
    let resume = match (&body.resume_prompt, &body.routine_wait) {
        (Some(prompt), None) => {
            let prompt = prompt.trim();
            if prompt.is_empty() || prompt.len() > 8192 {
                return Err(HandoffError::BadRequest);
            }
            let author = state.config.discord.owner_id.filter(|id| *id != 0);
            let (Some(author), Some(pool), Some(_)) =
                (author, state.pg_pool_ref(), state.health_registry.as_ref())
            else {
                return Err(HandoffError::Unavailable);
            };
            let target = match resolve_agent_turn_target(
                pool,
                state.health_registry.as_deref(),
                &body.agent_id,
                body.provider.as_deref(),
                body.channel_id.as_deref(),
            )
            .await
            {
                Ok(target) if target.channel_id != 0 => target,
                Ok(_) => return Err(HandoffError::Unavailable),
                Err(error) => return Ok(error.into_response()),
            };
            if body.channel_id.is_some() {
                let task = body
                    .task
                    .as_deref()
                    .unwrap_or("이 창에서 작업을 마쳐 주세요.")
                    .trim();
                if task.is_empty() || task.chars().count() > 512 || task.lines().count() > 2 {
                    return Err(HandoffError::BadRequest);
                }
                request = Some(card::Request {
                    channel: target.channel_id,
                    task: format!("{task}\n이유 · {reason}"),
                    no_thumbnail: body.no_thumbnail,
                });
            }
            let payload = json!({
                "channel_id":target.channel_id.to_string(),"handoff_parent":target.logical_channel(),
                "provider":target.provider.as_str(),"source":"handoff","origin_id":format!("handoff:{}",hex::encode(rand::random::<[u8;32]>())),
                "author_discord_user_id":author.to_string(),
                "text":format!("[도움 요청 · 완료] 화면을 다시 확인하고 이어서 진행해 주세요.\n{prompt}")
            });
            ResumeTarget::Human(body.agent_id, payload)
        }
        (None, Some(wait)) => {
            if caller != HumanInputCaller::ServerToken {
                return Err(HandoffError::Forbidden);
            }
            if body.channel_id.is_some() || body.provider.is_some() {
                return Err(HandoffError::BadRequest);
            }
            if !wait
                .link_available(
                    state.pg_pool_ref().ok_or(HandoffError::Unavailable)?,
                    &body.agent_id,
                )
                .await
                .map_err(|_| HandoffError::Unavailable)?
            {
                return Err(HandoffError::Closed);
            }
            ResumeTarget::Routine(wait.clone(), body.agent_id)
        }
        _ => return Err(HandoffError::BadRequest),
    };
    let (pid, window_id) = (body.pid, body.window_id);
    let (id, hash) = new_secret();
    drop(permit_creation(&state, &sessions).await?);
    let url = format!("{}/handoff/{id}", base.as_str().trim_end_matches('/'));
    let (app, browser) = sessions.backend.window_info(pid).await?;
    let created = tokio::spawn(async move {
        let mut session = Session {
            card: None,
            driver: format!("handoff-{hash}"),
            pid,
            window_id,
            viewer: None,
            expires: chrono::Utc::now(),
            capture: sessions.backend.check_window(pid, window_id).await?,
            active_stream: None,
            resume: Some(resume),
        };
        let activate = async {
            let tree = json!({
                "session": session.driver, "pid": pid, "window_id": window_id,
                "include_screenshot": false, "full_output": true,
                "tree_format": "elements", "max_depth": driver::INSPECTION_DEPTH,
            });
            let inspect = || driver::inspect(&sessions.driver_bin, &tree, browser);
            let show = request.as_ref().is_some_and(|r| !r.no_thumbnail);
            let before = if show { inspect().await } else { Err("hidden") };
            drop(permit_creation(&state, &sessions).await?);
            let mut preview = session
                .capture
                .preview(sessions.backend.as_ref(), before, inspect())
                .await;
            let args = json!({
                "session": session.driver, "pid": pid, "window_id": window_id,
                "include_accessibility_tree": false, "max_image_dimension": 0,
            });
            if let Err(error) = driver::call(&sessions.driver_bin, "get_window_state", args).await {
                if request.is_none() || matches!(error, HandoffError::WindowClosed) {
                    return Err(error);
                }
                preview = Err("driver");
            }
            let deployment = permit_creation(&state, &sessions).await?;
            let started = Instant::now();
            let (expires, deadline) = match session.resume.as_ref().ok_or(HandoffError::Closed)? {
                ResumeTarget::Routine(wait, agent) => {
                    let (expires, deadline) = wait
                        .bind(state.pg_pool_ref().ok_or(HandoffError::Unavailable)?, agent)
                        .await
                        .map_err(|_| HandoffError::Unavailable)?
                        .ok_or(HandoffError::Closed)?;
                    let deadline = Instant::from_std(deadline);
                    if deadline <= Instant::now() {
                        return Err(HandoffError::Closed);
                    }
                    (expires, deadline)
                }
                ResumeTarget::Human(..) => (
                    chrono::Utc::now() + chrono::TimeDelta::minutes(10),
                    started + std::time::Duration::from_secs(600),
                ),
            };
            if let Some(request) = request {
                let card = session.card.insert(
                    request
                        .reserve(
                            state.health_registry.as_deref(),
                            sessions.creation_root.as_deref(),
                        )
                        .await?,
                );
                session.capture.frames.borrow().as_ref().map_err(|e| *e)?;
                drop(permit_creation(&state, &sessions).await?);
                if let Err(reason) = preview {
                    tracing::info!(reason, "handoff thumbnail omitted");
                }
                card.publish(&request.task, &url, expires, (app, preview.ok()))
                    .await?;
                drop(permit_creation(&state, &sessions).await?);
                if deadline <= Instant::now() {
                    return Err(HandoffError::Closed);
                }
            }
            Ok((deployment, expires, deadline))
        }
        .await;
        let (deployment, expires, deadline) = match activate {
            Ok(active) => active,
            Err(error) => {
                session
                    .finish(&sessions.driver_bin, "요청을 취소했어요.")
                    .await;
                return Err(error);
            }
        };
        session.expires = expires;
        sessions.insert(hash, session, deadline);
        drop(deployment);
        Ok(json!({"url": url, "expires_at": expires}))
    })
    .await
    .map_err(|_| HandoffError::Unavailable)??;
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

async fn active(Extension(sessions): Extension<Sessions>) -> Json<Value> {
    Json(json!({"active": sessions.live().len()}))
}

fn link_origin(state: &AppState) -> Option<reqwest::Url> {
    if !state.config.cluster.runtime_profile.modules().dashboard
        || super::is_loopback_host(&super::resolve_secure_bind_host(&state.config).0)
    {
        return None;
    }
    let url = reqwest::Url::parse(&resolve_worker_api_base_url(&state.config.cluster)?).ok()?;
    (matches!(url.scheme(), "http" | "https") && !super::is_loopback_host(url.host_str()?))
        .then_some(url)
}

async fn frame(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Extension(sessions): Extension<Sessions>,
    Path(id): Path<String>,
) -> Result<Response, HandoffError> {
    let (hash, mut session) = open(&sessions, &id, &headers, peer, true).await?;
    let frame = session.capture.frames.borrow().clone()?;
    let (width, height) = frame.native;
    session.capture.displayed.send_replace(frame.native);
    let response = (
        [
            (header::CONTENT_TYPE.as_str(), "image/jpeg".to_owned()),
            ("x-px-w", width.to_string()),
            ("x-px-h", height.to_string()),
        ],
        frame.jpeg,
    )
        .into_response();
    if session.viewer.is_some() {
        return Ok(response);
    }
    let (token, viewer) = new_secret();
    if let Some(ResumeTarget::Human(agent, payload)) = &session.resume {
        let pool = state.pg_pool_ref().ok_or(HandoffError::Unavailable)?;
        shared_config::remember_handoff_viewer(
            pool,
            &format!("{hash}:{viewer}"),
            json!([agent, payload]),
            session.expires,
        )
        .await
        .map_err(|_| HandoffError::Unavailable)?;
    }
    session.viewer = Some(viewer);
    let cookie =
        format!("handoff_viewer={token}; HttpOnly; SameSite=Strict; Path=/api/handoff/{id}");
    Ok(([(header::SET_COOKIE, cookie)], response).into_response())
}

async fn stream(
    ws: WebSocketUpgrade,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Extension(sessions): Extension<Sessions>,
    Path(id): Path<String>,
) -> Result<Response, HandoffError> {
    if headers
        .get("sec-fetch-site")
        .is_some_and(|site| !site.as_bytes().eq_ignore_ascii_case(b"same-origin"))
    {
        return Err(HandoffError::Forbidden);
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok());
        host.zip(origin.to_str().ok())
            .and_then(|(host, origin)| {
                crate::server::web_surface::host_allowlist::matching_origin(host, origin)
            })
            .ok_or(HandoffError::Forbidden)?;
    }
    let (_, mut session) = open(&sessions, &id, &headers, peer, false).await?;
    let frames = session.capture.frames.subscribe();
    let displayed = session.capture.displayed.clone();
    let (active, replaced) = oneshot::channel();
    if let Some(previous) = session.active_stream.replace(active) {
        let _ = previous.send(());
    }
    Ok(ws
        .max_message_size(1024)
        .on_upgrade(move |socket| capture::stream(socket, frames, displayed, replaced)))
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Input {
    Click {
        u: f64,
        v: f64,
    },
    Drag {
        start_x: f64,
        start_y: f64,
        end_x: f64,
        end_y: f64,
        duration_ms: u64,
    },
    Text {
        text: String,
    },
    Key {
        key: String,
    },
}

impl Input {
    fn command(self, (width, height): (u32, u32)) -> Result<(&'static str, Value), HandoffError> {
        let pixel = |point: f64, size: u32| {
            if !(0.0..=1.0).contains(&point) || size == 0 {
                return Err(HandoffError::BadRequest);
            }
            Ok(((point * f64::from(size)).floor() as u32).min(size - 1))
        };
        Ok(match self {
            Self::Click { u, v } => (
                "click",
                json!({"x": pixel(u, width)?, "y": pixel(v, height)?}),
            ),
            Self::Drag {
                start_x,
                start_y,
                end_x,
                end_y,
                duration_ms,
            } => {
                let duration_ms = duration_ms.clamp(50, 10_000);
                let args = json!({
                    "from_x": pixel(start_x, width)?, "from_y": pixel(start_y, height)?,
                    "to_x": pixel(end_x, width)?, "to_y": pixel(end_y, height)?,
                    "duration_ms": duration_ms, "steps": (duration_ms / 16).clamp(20, 200),
                });
                ("drag", args)
            }
            Self::Text { text } if !text.is_empty() && text.len() <= 4096 => {
                ("type_text", json!({"text": text}))
            }
            Self::Key { key } if KEYS.contains(&key.as_str()) => ("press_key", json!({"key": key})),
            _ => return Err(HandoffError::BadRequest),
        })
    }
}

async fn input(
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Extension(sessions): Extension<Sessions>,
    Path(id): Path<String>,
    body: Result<Json<Input>, JsonRejection>,
) -> Result<Response, HandoffError> {
    let (_, mut session) = open(&sessions, &id, &headers, peer, false).await?;
    let Json(input) = body.map_err(|_| HandoffError::BadRequest)?;
    let capture = &session.capture;
    capture.frames.borrow().as_ref().map_err(|err| *err)?;
    let (tool, mut args) = input.command(*capture.displayed.borrow())?;
    args["session"] = json!(session.driver);
    args["pid"] = json!(session.pid);
    args["window_id"] = json!(session.window_id);
    let frames = capture.frames.subscribe();
    #[cfg(target_os = "macos")]
    if tool == "click" {
        capture.tap();
    }
    let result = driver::input(&sessions.driver_bin, tool, args, frames).await;
    if matches!(result, Err(HandoffError::WindowClosed)) {
        session.capture.stop(HandoffError::WindowClosed);
    }
    result?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn done(
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    State(state): State<AppState>,
    Extension(sessions): Extension<Sessions>,
    Path(id): Path<String>,
) -> Result<Response, HandoffError> {
    tokio::spawn(async move {
        check_peer(&headers, peer, false)?;
        let hash = secret_hash(&id).ok_or(HandoffError::Closed)?;
        let viewer = viewer(&headers).ok_or(HandoffError::Closed)?;
        let mut live = sessions.lock(&hash).await;
        if let Some(session) = &live
            && session
                .viewer
                .as_ref()
                .is_none_or(|v| !crate::utils::auth::constant_time_token_eq(v, &viewer))
        {
            return Err(HandoffError::Closed);
        }
        let pool = state.pg_pool_ref().ok_or(HandoffError::Unavailable)?;
        let result = match live.as_ref().and_then(|session| session.resume.as_ref()) {
            Some(ResumeTarget::Routine(wait, agent)) => wait
                .complete(pool, agent)
                .await
                .map_err(|_| HandoffError::Unavailable)?
                .then_some(("delivered", None)),
            _ => {
                let key = format!("{hash}:{viewer}");
                let unavailable = HandoffError::Unavailable;
                let viewer = shared_config::Setting("handoff_viewer", &key);
                let claim = shared_config::claim_handoff_viewer(pool, &key)
                    .await
                    .map_err(|_| unavailable)?
                    .ok_or(HandoffError::Closed)?;
                let (agent, payload, _): (String, Value, String) =
                    serde_json::from_str(&claim).map_err(|_| unavailable)?;
                let caller = HumanInputCaller::CompletedHandoff;
                let raw = payload.to_string().into();
                let send = deliver_turn_input(
                    caller,
                    State(state.clone()),
                    Path(agent.clone()),
                    HeaderMap::new(),
                    raw,
                )
                .await;
                let retryable = send.0.is_server_error();
                let outcome = resume_status(send, &payload["channel_id"]);
                if retryable && outcome.0 == "failed" {
                    let original = json!([agent, payload]).to_string();
                    viewer
                        .exchange(pool, &claim, &original)
                        .await
                        .map_err(|_| unavailable)?;
                    return Err(unavailable);
                }
                if !viewer
                    .delete_value(pool, &claim)
                    .await
                    .map_err(|_| unavailable)?
                {
                    return Err(HandoffError::Closed);
                }
                Some(outcome)
            }
        };
        if let Some(session) = &mut live {
            session.resume.take();
            session
                .finish(&sessions.driver_bin, "화면 공유가 끝났어요.")
                .await;
            sessions.remove(&hash);
        }
        let (status, error) = result.ok_or(HandoffError::Closed)?;
        let body = json!({"ok": true, "resume_status": status, "resume_error": error});
        Ok(Json(body).into_response())
    })
    .await
    .map_err(|_| HandoffError::Unavailable)?
}

fn new_secret() -> (String, String) {
    let bytes: [u8; 16] = rand::random();
    (
        URL_SAFE_NO_PAD.encode(bytes),
        format!("{:x}", Sha256::digest(bytes)),
    )
}

fn secret_hash(secret: &str) -> Option<String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(secret)
        .ok()
        .filter(|bytes| bytes.len() == 16)?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}
