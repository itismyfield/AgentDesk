mod driver;
mod store;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::agents_turn_deliver::deliver_without_origin;
use super::agents_turn_target::resolve_agent_turn_target;
use super::auth::{HumanInputCaller, is_tailnet_peer};
use super::{ApiRouter, AppState, protected_api_domain};
use crate::domain::human_input::HumanInputDelivery;
use crate::services::cluster::session_routing::resolve_worker_api_base_url;
use crate::services::discord::health::HumanInputRequest;
use store::{Session, Sessions};
use tokio::sync::OwnedMutexGuard;

const CLOSED_MESSAGE: &str =
    "이 링크는 닫혔어요. 일을 마쳤다면 아이메시지로 \"했어\"라고 답해 주세요";
const KEYS: [&str; 8] = [
    "Return", "Delete", "Tab", "Escape", "Up", "Down", "Left", "Right",
];

pub(super) fn router(state: AppState, driver_bin: PathBuf) -> ApiRouter {
    protected_api_domain(
        Router::new().route("/handoffs", post(create).get(active)),
        state,
    )
    .merge(
        Router::new()
            .route("/handoffs/{id}/frame", get(frame))
            .route("/handoffs/{id}/input", post(input))
            .route("/handoffs/{id}/done", post(done)),
    )
    .layer(Extension(Sessions {
        driver_bin: Arc::new(driver_bin),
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
    let presented = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .find_map(|cookie| {
            cookie
                .trim()
                .strip_prefix("handoff_viewer=")
                .and_then(secret_hash)
        });
    match (&session.viewer, presented) {
        (None, _) if claim => Ok((hash, session)),
        (Some(expected), Some(presented))
            if crate::utils::auth::constant_time_token_eq(expected, &presented) =>
        {
            Ok((hash, session))
        }
        _ => Err(HandoffError::Closed),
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
    _: HumanInputCaller,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    State(state): State<AppState>,
    Extension(sessions): Extension<Sessions>,
    body: Result<Json<Create>, JsonRejection>,
) -> Result<Response, HandoffError> {
    check_peer(&headers, peer, true)?;
    let base = link_origin(&state).ok_or(HandoffError::NodeNotServing)?;
    let Json(body) = body.map_err(|_| HandoffError::BadRequest)?;
    let prompt = body.resume_prompt.trim();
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
    let request = HumanInputRequest {
        channel_id: poise::serenity_prelude::ChannelId::new(target.channel_id),
        provider: target.provider,
        text: format!("[도움 요청 · 완료] 화면을 다시 확인하고 이어서 진행해 주세요.\n{prompt}"),
        author_id: author,
        source: "handoff".into(),
        metadata: Some(json!({"human_input": {
            "source": "handoff", "author_discord_user_id": author.to_string(),
        }})),
        channel_name_hint: (target.thread.is_none()
            && !target.primary_channel.chars().all(|ch| ch.is_ascii_digit()))
        .then_some(target.primary_channel),
    };
    let (id, hash) = new_secret();
    let mut session = Session {
        driver: format!("handoff-{hash}"),
        pid: body.pid,
        window_id: body.window_id,
        viewer: None,
        seq: 0,
        content: None,
        resume: Some((request, target.thread)),
    };
    capture(&sessions, &mut session).await?;
    sessions.insert(hash, session);
    let url = format!("{}/handoff/{id}", base.as_str().trim_end_matches('/'));
    let expires_at = chrono::Utc::now() + chrono::TimeDelta::minutes(10);
    let created = json!({"url": url, "expires_at": expires_at});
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
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Extension(sessions): Extension<Sessions>,
    Path(id): Path<String>,
) -> Result<Response, HandoffError> {
    let (_, mut session) = open(&sessions, &id, &headers, peer, true).await?;
    let claimed = session.viewer.is_none().then(new_secret);
    let (_, _, response) = capture(&sessions, &mut session).await?;
    if let Some((_, viewer)) = &claimed {
        session.viewer = Some(viewer.clone());
    }
    let Some((token, _)) = claimed else {
        return Ok(response);
    };
    let cookie =
        format!("handoff_viewer={token}; HttpOnly; SameSite=Strict; Path=/api/handoffs/{id}");
    Ok(([(header::SET_COOKIE, cookie)], response).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    u: Option<f64>,
    v: Option<f64>,
    frame_seq: Option<u64>,
    text: Option<String>,
    key: Option<String>,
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
    let (tool, mut args) = match (input.u, input.v, input.frame_seq, input.text, input.key) {
        (Some(u), Some(v), Some(frame_seq), None, None) => {
            if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                return Err(HandoffError::BadRequest);
            }
            let (width, height, response) = capture(&sessions, &mut session).await?;
            if session.seq != frame_seq {
                return Ok((StatusCode::CONFLICT, response).into_response());
            }
            let pixel =
                |point: f64, size: u32| ((point * f64::from(size)).floor() as u32).min(size - 1);
            (
                "click",
                json!({"x": pixel(u, width), "y": pixel(v, height)}),
            )
        }
        (None, None, None, Some(text), None) if !text.is_empty() && text.len() <= 4096 => {
            ("type_text", json!({"text": text}))
        }
        (None, None, None, None, Some(key)) if KEYS.contains(&key.as_str()) => {
            ("press_key", json!({"key": key}))
        }
        _ => return Err(HandoffError::BadRequest),
    };
    args["session"] = json!(session.driver);
    args["pid"] = json!(session.pid);
    args["window_id"] = json!(session.window_id);
    driver::call(&sessions.driver_bin, tool, args, None).await?;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let (_, _, response) = capture(&sessions, &mut session).await?;
    Ok(response)
}

async fn done(
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    State(state): State<AppState>,
    Extension(sessions): Extension<Sessions>,
    Path(id): Path<String>,
) -> Result<Response, HandoffError> {
    tokio::spawn(async move {
        let (hash, mut session) = open(&sessions, &id, &headers, peer, false).await?;
        let registry = state.health_registry.ok_or(HandoffError::Unavailable)?;
        let (request, thread) = session.resume.take().ok_or(HandoffError::Closed)?;
        driver::close(&sessions.driver_bin, &session.driver).await;
        let error = match deliver_without_origin(&registry, thread.as_ref(), request).await {
            Ok(HumanInputDelivery::Unconfirmed { .. }) => Some("inject_unconfirmed"),
            Ok(_) => None,
            Err(error) => Some(error.kind()),
        };
        sessions.remove(&hash);
        let status = error.map_or("delivered", |_| "failed");
        let body = json!({"ok": true, "resume_status": status, "resume_error": error});
        Ok(Json(body).into_response())
    })
    .await
    .map_err(|_| HandoffError::Unavailable)?
}

async fn capture(
    sessions: &Sessions,
    session: &mut Session,
) -> Result<(u32, u32, Response), HandoffError> {
    let dir = tempfile::tempdir().map_err(|_| HandoffError::Unavailable)?;
    let path = dir.path().join("window.png");
    let args = json!({
        "session": session.driver, "pid": session.pid, "window_id": session.window_id,
        "include_accessibility_tree": false, "max_image_dimension": 1280,
    });
    driver::call(&sessions.driver_bin, "get_window_state", args, Some(&path)).await?;
    let png = tokio::fs::read(&path).await.unwrap_or_default();
    let mut decoder = png::Decoder::new(std::io::Cursor::new(&png));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(|_| HandoffError::Unavailable)?;
    let (width, height) = reader.info().size();
    if width > 1280 || height > 1280 || reader.info().animation_control.is_some() {
        return Err(HandoffError::Unavailable);
    }
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or(HandoffError::Unavailable)?
    ];
    let info = reader
        .next_frame(&mut pixels)
        .map_err(|_| HandoffError::Unavailable)?;
    let hash = Sha256::new()
        .chain_update(width.to_be_bytes())
        .chain_update(height.to_be_bytes())
        .chain_update([info.color_type as u8, info.bit_depth as u8])
        .chain_update(pixels);
    let content = Some(hash.finalize().into());
    if session.content != content {
        session.content = content;
        session.seq += 1;
    }
    let headers = [
        (header::CONTENT_TYPE.as_str(), "image/png".to_owned()),
        ("x-frame-seq", session.seq.to_string()),
        ("x-px-w", width.to_string()),
        ("x-px-h", height.to_string()),
    ];
    Ok((width, height, (headers, png).into_response()))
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

enum HandoffError {
    Forbidden,
    BadRequest,
    Closed,
    Unavailable,
    NodeNotServing,
    WindowClosed,
    DirectOnly,
    InputRefused,
    NoFocusedTextInput,
}

impl IntoResponse for HandoffError {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Self::Forbidden => (StatusCode::FORBIDDEN, "handoff_peer_forbidden"),
            Self::BadRequest => (StatusCode::BAD_REQUEST, "invalid_handoff_request"),
            Self::Closed => (StatusCode::GONE, "handoff_closed"),
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "handoff_unavailable"),
            Self::NodeNotServing => (StatusCode::SERVICE_UNAVAILABLE, "handoff_node_not_serving"),
            Self::WindowClosed => (StatusCode::CONFLICT, "window_closed"),
            Self::DirectOnly => (StatusCode::FORBIDDEN, "direct_only"),
            Self::InputRefused => (StatusCode::CONFLICT, "input_refused"),
            Self::NoFocusedTextInput => (StatusCode::CONFLICT, "no_focused_text_input"),
        };
        let message = matches!(self, Self::Closed).then_some(CLOSED_MESSAGE);
        (status, Json(json!({"error": error, "message": message}))).into_response()
    }
}
