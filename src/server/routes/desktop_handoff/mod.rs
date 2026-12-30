mod capture;
mod card;
mod driver;
mod error;
mod store;
#[cfg(test)]
pub(super) mod tests;

use std::net::{IpAddr, SocketAddr};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, LazyLock};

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
use crate::server::web_surface::host_allowlist::{interface_ips, matching_origin};
use crate::services::cluster::session_routing::resolve_worker_api_base_url;
use crate::services::routines::store::ScreenWaitRef;
use error::HandoffError::{self, Closed, Unavailable};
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
        Router::new()
            .route("/handoffs", post(create).get(active))
            .route("/handoffs/close", post(close)),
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

fn direct_peer(
    headers: &HeaderMap,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Result<SocketAddr, HandoffError> {
    let forwarded =
        headers.contains_key(header::FORWARDED) || headers.contains_key("x-forwarded-for");
    peer.filter(|_| !forwarded)
        .map(|Extension(ConnectInfo(peer))| peer)
        .ok_or(HandoffError::Forbidden)
}

fn check_creator(
    headers: &HeaderMap,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Result<(), HandoffError> {
    let browser = headers.keys().any(|name| {
        [header::ORIGIN, header::REFERER].contains(name) || name.as_str().starts_with("sec-fetch-")
    });
    let loopback = direct_peer(headers, peer)?
        .ip()
        .to_canonical()
        .is_loopback();
    (loopback && !browser)
        .then_some(())
        .ok_or(HandoffError::Forbidden)
}

fn viewing_device(
    headers: &HeaderMap,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Result<IpAddr, HandoffError> {
    let peer = direct_peer(headers, peer)?;
    let device = peer.ip().to_canonical();
    (is_tailnet_peer(Some(peer)) && !interface_ips().contains(&device))
        .then_some(device)
        .ok_or(HandoffError::Forbidden)
}

async fn open(
    sessions: &Sessions,
    id: &str,
    headers: &HeaderMap,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    claim: bool,
) -> Result<(String, IpAddr, OwnedMutexGuard<Session>), HandoffError> {
    let device = viewing_device(headers, peer)?;
    let hash = secret_hash(id).ok_or(Closed)?;
    let session = sessions.lock(&hash).await.ok_or(Closed)?;
    if session.device.map_or(!claim, |first| first != device) {
        return Err(Closed);
    }
    Ok((hash, device, session))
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
    use crate::services::chat::restart_terminal_proof::{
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

const HUMAN_ONLY: [(&str, &str); 4] = [
    ("payment", "직접 결제 승인이 필요해요."),
    ("verification", "본인 인증이 필요해요."),
    ("captcha", "사람인지 확인해 주세요."),
    ("trust", "폴더 신뢰 여부를 직접 결정해 주세요."),
];

static REASON_HELP: LazyLock<String> = LazyLock::new(|| {
    let kinds = HUMAN_ONLY.map(|(kind, _)| kind).join(", ");
    format!(
        "직접 시도한 방법(tried)과 막힌 이유(blocked, 한 줄 100자 이내)를 적거나 human_only({kinds}) 중 하나만 고르세요. 로그인과 약관은 autofill-login 스킬로 먼저 해 본다. 맥북과 맥미니 중 1Password 가 풀려 있는 쪽을 쓴다."
    )
});

pub(crate) fn handoff_reason<'a>(
    tried: Option<&str>,
    blocked: Option<&'a str>,
    human: Option<&str>,
) -> Result<&'a str, &'static str> {
    match (tried.map(str::trim), blocked.map(str::trim), human) {
        (None, None, Some(human)) => HUMAN_ONLY
            .iter()
            .find(|(kind, _)| *kind == human)
            .map(|(_, reason)| *reason)
            .ok_or(REASON_HELP.as_str()),
        (Some(method), Some(reason), None)
            if !method.is_empty()
                && !reason.is_empty()
                && reason.chars().count() <= 100
                && !reason.contains(char::is_control)
                && !reason.contains(['\u{2028}', '\u{2029}']) =>
        {
            Ok(reason)
        }
        _ => Err(REASON_HELP.as_str()),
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
    check_creator(&headers, peer)?;
    drop(permit_creation(&state, &sessions).await?);
    let mut base = link_origin(&state).ok_or(HandoffError::NodeNotServing)?;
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
                return Err(Unavailable);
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
                Ok(_) => return Err(Unavailable),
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
                    task: task.to_owned(),
                    reason: reason.to_owned(),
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
                .link_available(state.pg_pool_ref().ok_or(Unavailable)?, &body.agent_id)
                .await
                .map_err(|_| Unavailable)?
            {
                return Err(Closed);
            }
            ResumeTarget::Routine(wait.clone(), body.agent_id)
        }
        _ => return Err(HandoffError::BadRequest),
    };
    let (pid, window_id) = (body.pid, body.window_id);
    let (id, hash) = new_secret();
    drop(permit_creation(&state, &sessions).await?);
    if let Some(url::Host::Ipv4(ip)) = base.host()
        && crate::cluster_join::is_tailnet_ip(ip.into())
        && let Some(name) = sessions.backend.tailnet_name().await
    {
        base.set_host(Some(&name)).map_err(|_| Unavailable)?;
    }
    let url = format!("{}/handoff/{id}", base.as_str().trim_end_matches('/'));
    let app = sessions.backend.app_name(pid).await?;
    let created = tokio::spawn(async move {
        let mut session = Session {
            card: None,
            driver: format!("handoff-{hash}"),
            pid,
            window_id,
            device: None,
            expires: chrono::Utc::now(),
            capture: sessions.backend.check_window(pid, window_id).await?,
            active_stream: None,
            resume: Some(resume),
        };
        let activate = async {
            drop(permit_creation(&state, &sessions).await?);
            let args = json!({
                "session": session.driver, "pid": pid, "window_id": window_id,
                "include_accessibility_tree": false, "max_image_dimension": 0,
            });
            if let Err(error) = driver::call(&sessions.driver_bin, "get_window_state", args).await
                && (request.is_none() || matches!(error, HandoffError::WindowClosed))
            {
                return Err(error);
            }
            let deployment = permit_creation(&state, &sessions).await?;
            let started = Instant::now();
            let (expires, deadline) = match session.resume.as_ref().ok_or(Closed)? {
                ResumeTarget::Routine(wait, agent) => {
                    let (expires, deadline) = wait
                        .bind(state.pg_pool_ref().ok_or(Unavailable)?, agent)
                        .await
                        .map_err(|_| Unavailable)?
                        .ok_or(Closed)?;
                    let deadline = Instant::from_std(deadline);
                    if deadline <= Instant::now() {
                        return Err(Closed);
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
                let preview = match request.no_thumbnail {
                    true => Err("hidden"),
                    false => session.capture.preview(sessions.backend.as_ref()),
                };
                if let Err(reason) = preview {
                    tracing::info!(reason, "handoff thumbnail omitted");
                }
                card.publish(&request, &url, expires, &app, preview.ok())
                    .await?;
                drop(permit_creation(&state, &sessions).await?);
                if deadline <= Instant::now() {
                    return Err(Closed);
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
    .map_err(|_| Unavailable)??;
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
    let (hash, device, mut session) = open(&sessions, &id, &headers, peer, true).await?;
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
    if session.device.is_some() {
        return Ok(response);
    }
    if let Some(ResumeTarget::Human(agent, payload)) = &session.resume {
        let pool = state.pg_pool_ref().ok_or(Unavailable)?;
        let key = format!("{hash}:{device}");
        let target = json!([agent, payload]);
        shared_config::remember_handoff_device(pool, &key, target, session.expires).await?;
    }
    session.device = Some(device);
    Ok(response)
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
            .and_then(|(host, origin)| matching_origin(host, origin))
            .ok_or(HandoffError::Forbidden)?;
    }
    let (_, _, mut session) = open(&sessions, &id, &headers, peer, false).await?;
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
    let (_, _, mut session) = open(&sessions, &id, &headers, peer, false).await?;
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
        let device = viewing_device(&headers, peer)?;
        let hash = secret_hash(&id).ok_or(Closed)?;
        let mut live = sessions.lock(&hash).await;
        if live.as_ref().is_some_and(|s| s.device != Some(device)) {
            return Err(Closed);
        }
        let pool = state.pg_pool_ref().ok_or(Unavailable)?;
        let result = match live.as_ref().and_then(|session| session.resume.as_ref()) {
            Some(ResumeTarget::Routine(wait, agent)) => wait
                .complete(pool, agent)
                .await
                .map_err(|_| Unavailable)?
                .then_some(("delivered", None)),
            _ => {
                let key = format!("{hash}:{device}");
                let claim_key = shared_config::Setting("handoff_device", &key);
                let claim = shared_config::claim_handoff_device(pool, &key)
                    .await?
                    .ok_or(Closed)?;
                let (agent, payload, _): (String, Value, String) =
                    serde_json::from_str(&claim).map_err(|_| Unavailable)?;
                let caller = HumanInputCaller::CompletedHandoff;
                let target = Path(agent.clone());
                let headers = HeaderMap::new();
                let raw = payload.to_string().into();
                let send =
                    deliver_turn_input(caller, State(state.clone()), target, headers, raw).await;
                let retryable = send.0.is_server_error();
                let outcome = resume_status(send, &payload["channel_id"]);
                if retryable && outcome.0 == "failed" {
                    let original = json!([agent, payload]).to_string();
                    claim_key.exchange(pool, &claim, &original).await?;
                    return Err(Unavailable);
                }
                if !claim_key.delete_value(pool, &claim).await? {
                    return Err(Closed);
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
        let (status, error) = result.ok_or(Closed)?;
        let body = json!({"ok": true, "resume_status": status, "resume_error": error});
        Ok(Json(body).into_response())
    })
    .await
    .map_err(|_| Unavailable)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Close {
    agent_id: String,
    id: String,
}

async fn close(
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    State(state): State<AppState>,
    Extension(sessions): Extension<Sessions>,
    body: Result<Json<Close>, JsonRejection>,
) -> Result<Response, HandoffError> {
    check_creator(&headers, peer)?;
    let Json(Close { agent_id, id }) = body.map_err(|_| HandoffError::BadRequest)?;
    let hash = secret_hash(&id).ok_or(HandoffError::BadRequest)?;
    tokio::spawn(async move {
        let live = sessions.lock(&hash).await;
        if let Some(session) = &live {
            match &session.resume {
                Some(ResumeTarget::Human(agent, _)) if *agent == agent_id => {}
                _ => return Err(HandoffError::Forbidden),
            }
        }
        let pool = state.pg_pool_ref().ok_or(Unavailable)?;
        shared_config::forget_handoff_device(pool, &hash, &agent_id).await?;
        if let Some(mut session) = live {
            session.resume.take();
            session
                .finish(&sessions.driver_bin, "이제 필요 없어요.")
                .await;
            sessions.remove(&hash);
        }
        Ok(Json(json!({"ok": true})).into_response())
    })
    .await
    .map_err(|_| Unavailable)?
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
