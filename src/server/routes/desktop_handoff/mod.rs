mod capture;
mod card;
mod driver;
#[cfg(target_os = "macos")]
pub(crate) use capture::window_list;
pub(crate) use driver::{is_browser_window, release_terminal};
mod error;
pub(crate) use error::BROWSER_TARGET_REQUIRED;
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
use card::{new_secret, secret_hash};
use serde::Deserialize;
use serde_json::{Value, json};

use super::agents_turn_deliver::{deliver_turn_input, resume_status};
use super::agents_turn_target::resolve_agent_turn_target;
use super::auth::{HumanInputCaller, from_peer_server, is_tailnet_peer};
use super::respond::present;
use super::{ApiRouter, AppState, protected_api_domain};
use crate::cluster_join::tailnet_url;
use crate::db::postgres::shared_config;
use crate::server::web_surface::host_allowlist::{interface_ips, matching_origin};
use crate::services::chat::outbound::bot_http;
use crate::services::chat::pg_wakeup::{Topic, subscribe};
use crate::services::cluster::{node_registry, session_routing::resolve_worker_api_base_url};
use crate::services::routines::store::ScreenWaitRef;
use crate::services::session_forwarding::{self as forwarding, ForwardResolution};
use error::HandoffError::{self, BadRequest, Closed, Forbidden, NodeNotServing, Unavailable};
use error::Reply;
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
        if cfg!(target_os = "macos") {
            "/Applications/TailRemote.app/Contents/MacOS/TailRemote"
        } else {
            "tailremote"
        }
        .into(),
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
    tailremote: PathBuf,
    backend: Arc<dyn capture::CaptureBackend>,
    creation_root: Option<PathBuf>,
    deploy_lock: Option<PathBuf>,
) -> ApiRouter {
    let desktop = Arc::new(driver::Desktop {
        driver_bin: Arc::new(driver_bin),
        tailremote,
        creation_root,
        backend,
        cards: Default::default(),
        opening: Default::default(),
    });
    let mut recovery = tokio::task::JoinSet::new();
    let wake = state
        .pg_pool_ref()
        .map(|pool| subscribe(pool, Topic::Handoff));
    recovery.spawn(card::recover(state.clone(), desktop.clone(), wake));
    let sessions = Sessions {
        desktop,
        deploy_lock,
        entries: Arc::default(),
    };
    let press: Arc<bot_http::Handoff> = {
        let state = state.clone();
        let sessions = sessions.clone();
        Arc::new(move |id, message| {
            let task = complete(state.clone(), sessions.clone(), id, None, message);
            Box::pin(async move {
                match task.await {
                    Ok(Json(v)) => match v["resume_status"].as_str() {
                        Some("delivered") => Ok(true),
                        Some("failed") => Err("화면을 닫았지만 대화 재개에 실패했어요."),
                        _ => Err("화면 요청은 끝났지만 대화가 이어졌는지 확인하지 못했어요."),
                    },
                    Err(Closed) => Ok(false),
                    Err(_) => Err("완료를 처리하지 못했어요. 잠시 뒤 다시 눌러 주세요."),
                }
            })
        })
    };
    if let Some(registry) = state.health_registry.as_deref() {
        bot_http::clients(registry)
            .handoff
            .send_replace(Some(Arc::downgrade(&press)));
    }
    protected_api_domain(
        Router::new()
            .route("/handoffs", post(create).get(active))
            .route("/handoffs/close", post(close)),
        state,
    )
    .merge(
        Router::new()
            .route("/handoff/{id}/screen", get(frame).post(open_screen))
            .route("/handoff/{id}/stream", get(stream))
            .route("/handoff/{id}/input", post(input))
            .route("/handoff/{id}/done", post(done)),
    )
    .layer(Extension(sessions))
    .layer(Extension((press, Arc::new(recovery))))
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
        .ok_or(Forbidden)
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
    (loopback && !browser).then_some(()).ok_or(Forbidden)
}

fn viewing_device(
    headers: &HeaderMap,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Result<IpAddr, HandoffError> {
    let peer = direct_peer(headers, peer)?;
    let device = peer.ip().to_canonical();
    (is_tailnet_peer(Some(peer)) && !interface_ips().contains(&device))
        .then_some(device)
        .ok_or(Forbidden)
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

fn deploy_lock_open(
    root: &FsPath,
    configured_lock: Option<&FsPath>,
) -> Result<Option<std::fs::File>, HandoffError> {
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

async fn permit_open<'a>(
    state: &AppState,
    sessions: &'a Sessions,
) -> Result<&'a FsPath, HandoffError> {
    use crate::services::chat::restart_terminal_proof::{
        RestartTerminalProof, file_nonce, terminal_proof,
    };
    if let Some(registry) = state.health_registry.as_ref()
        && registry.restart_in_progress().await
    {
        return Err(HandoffError::Restarting);
    }
    let root = sessions
        .desktop
        .creation_root
        .as_deref()
        .ok_or(HandoffError::Restarting)?;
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
    Ok(root)
}

async fn permit_creation(
    state: &AppState,
    sessions: &Sessions,
) -> Result<Option<std::fs::File>, HandoffError> {
    let root = permit_open(state, sessions).await?;
    deploy_lock_open(root, sessions.deploy_lock.as_deref())
}

const HUMAN_ONLY: [(&str, &str); 4] = [
    ("payment", "직접 결제 승인이 필요해요."),
    ("verification", "본인 인증이 필요해요."),
    ("captcha", "사람인지 확인해 주세요."),
    ("trust", "허용할지 직접 결정해 주세요."),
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

async fn preflight_card(
    desktop: &driver::Desktop,
    args: &Value,
    pid: i32,
    has_target: bool,
    known_app: Option<&str>,
) -> axum::response::Result<()> {
    let window_row = desktop.check_visible_unobstructed(args).await?;
    if has_target {
        return Ok(());
    }
    let fetched_app = if known_app.is_none() && !driver::is_browser_window(&window_row, None) {
        desktop.backend.app_name(pid).await.ok()
    } else {
        None
    };
    let app_name = known_app.or(fetched_app.as_deref());
    if driver::is_browser_window(&window_row, app_name) {
        return Err(HandoffError::BrowserTargetRequired.into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    agent_id: String,
    channel_id: Option<String>,
    provider: Option<String>,
    expect_text: Option<String>,
    task: Option<String>,
    tried: Option<String>,
    blocked: Option<String>,
    human_only: Option<String>,
    #[serde(default)]
    no_thumbnail: bool,
    space: Option<driver::Space>,
    terminal: Option<PathBuf>,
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
    let base = link_origin(&state);
    if base.is_none() && !body.as_ref().is_ok_and(|Json(b)| b.channel_id.is_some()) {
        return Err(NodeNotServing);
    }
    let Json(body) = body.map_err(|_| BadRequest)?;
    if let Some(text) = &body.expect_text
        && (text.trim().is_empty() || body.channel_id.is_none() || body.space.is_some())
    {
        return Err(BadRequest);
    }
    if body.space.is_some() && body.channel_id.is_none() {
        return Err(BadRequest);
    }
    let reason = handoff_reason(
        body.tried.as_deref(),
        body.blocked.as_deref(),
        body.human_only.as_deref(),
    )
    .map_err(HandoffError::Reason)?;
    let pool = state.pg_pool_ref().ok_or(Unavailable)?;
    let registry = state.health_registry.as_deref();
    let mut request = None;
    let resume = match (&body.resume_prompt, &body.routine_wait) {
        (Some(prompt), None) => {
            let prompt = prompt.trim();
            if prompt.is_empty() || prompt.len() > 8192 {
                return Err(BadRequest);
            }
            let Some(author) = state.config.discord.owner_id.filter(|id| *id != 0) else {
                return Err(Unavailable);
            };
            let target = match resolve_agent_turn_target(
                pool,
                Some(registry.ok_or(Unavailable)?),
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
                    return Err(BadRequest);
                }
                request = Some(card::Request {
                    channel: target.channel_id,
                    author: format!("{}:{}", target.provider.as_str(), target.logical_channel()),
                    task: task.to_owned(),
                    reason: reason.to_owned(),
                    no_thumbnail: body.no_thumbnail,
                    terminal: body.terminal.clone(),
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
                return Err(Forbidden);
            }
            if body.channel_id.is_some() || body.provider.is_some() {
                return Err(BadRequest);
            }
            let link = wait.link_available(pool, &body.agent_id).await;
            if !link.map_err(|_| Unavailable)? {
                return Err(Closed);
            }
            ResumeTarget::Routine(wait.clone(), body.agent_id)
        }
        _ => return Err(BadRequest),
    };
    let (pid, window_id, mut space) = (body.pid, body.window_id, body.space);
    let (id, hash) = new_secret();
    drop(permit_creation(&state, &sessions).await?);
    let pool = pool.clone();
    let created = tokio::spawn(async move {
        let desktop = &sessions.desktop;
        let _guard = desktop.cards.lock().await;
        let mut session = Session {
            card: None,
            driver: driver::new_session(),
            pid,
            window_id,
            terminal: body.terminal,
            device: None,
            expires: None,
            capture: None,
            active_stream: None,
            resume: Some(resume),
        };
        let mut key = None;
        let activate: axum::response::Result<_> = async {
            drop(permit_creation(&state, &sessions).await?);
            let mut args = json!({"session":session.driver,"pid":pid,"window_id":window_id});
            let mut target = None;
            let (url, mut footer) = if let Some(request) = &request
                && desktop.available().await?
            {
                preflight_card(
                    desktop,
                    &args,
                    pid,
                    body.expect_text.is_some() || space.is_some(),
                    None,
                )
                .await?;
                if let Some(space) = space.as_mut() {
                    desktop.check_space(space).await?;
                }
                let base = card_origin(&state, &pool, desktop).await.ok_or(
                    HandoffError::Remote(
                        "화면을 열 허브 주소를 찾지 못했어요. 허브가 켜져 있는지 확인해 주세요.",
                    ),
                )?;
                target = Some(driver::Target {
                    title: card::first_sentence(&request.task).0.to_owned(),
                    pid,
                    window_id,
                    space: space.take(),
                    expect_text: body
                        .expect_text
                        .as_deref()
                        .map(str::trim)
                        .map(str::to_owned),
                    terminal: session.terminal.clone(),
                });
                (
                    format!("{base}/handoff/{id}"),
                    if desktop.backend.macos() {
                        "TailRemote".into()
                    } else {
                        "TailRemote · 다른 창도 함께 보여요".into()
                    },
                )
            } else {
                let base = named_host(base.ok_or(NodeNotServing)?, desktop).await;
                let app = desktop.backend.app_name(pid).await?;
                if request.is_some() {
                    preflight_card(
                        desktop,
                        &args,
                        pid,
                        body.expect_text.is_some() || space.is_some(),
                        Some(&app),
                    )
                    .await?;
                }
                if let Some(space) = &mut space {
                    tokio::time::sleep_until(desktop.show_space(&args, space).await?).await;
                }
                session.capture = Some(desktop.backend.check_window(pid, window_id).await?);
                args["include_accessibility_tree"] = json!(false);
                args["max_image_dimension"] = json!(0);
                if let Err(error) =
                    driver::call(&desktop.driver_bin, "get_window_state", args.clone()).await
                    && (request.is_none() || matches!(error, HandoffError::WindowClosed))
                {
                    return Err(error.into());
                }
                (format!("{base}/handoff/{id}"), app)
            };
            let deployment = permit_creation(&state, &sessions).await?;
            let (expires, deadline) = match session.resume.as_ref().ok_or(Closed)? {
                ResumeTarget::Routine(wait, agent) => {
                    let bound = wait.bind(&pool, agent).await.map_err(|_| Unavailable)?;
                    let (expires, deadline) = bound.ok_or(Closed)?;
                    Some((expires, Instant::from_std(deadline)))
                }
                ResumeTarget::Human(..) if target.is_some() => None,
                ResumeTarget::Human(..) => Some((
                    chrono::Utc::now() + chrono::TimeDelta::minutes(10),
                    Instant::now() + std::time::Duration::from_secs(600),
                )),
            }
            .unzip();
            if let Some(request) = request {
                if let Some(text) = body.expect_text {
                    desktop.verify_view(args, text.trim()).await?;
                }
                let remote = target.as_ref().map(|target| (hash.as_str(), target));
                let reserved = request.reserve(&state, desktop, remote).await?;
                let card = session.card.insert(reserved);
                drop(permit_creation(&state, &sessions).await?);
                let mut preview = None;
                if let (Some(capture), Some(end)) = (&session.capture, expires) {
                    let frame = capture.frames.borrow().clone()?;
                    let local = end.with_timezone(&chrono_tz::Asia::Seoul);
                    footer.push_str(&local.format(" · %H:%M까지").to_string());
                    if !request.no_thumbnail {
                        preview = desktop.backend.thumbnail(frame);
                    }
                }
                if remote.is_some()
                    && let Some(ResumeTarget::Human(agent, payload)) = &session.resume
                {
                    let node = state.cluster_instance_id.as_deref();
                    let target = json!([agent, payload, null, node]);
                    let source = key.insert(card.key(&hash));
                    shared_config::remember_handoff_device(&pool, source, target, None)
                        .await
                        .map_err(HandoffError::from)?;
                }
                let close_id = remote.map(|_| id.as_str());
                card.publish(&request, &url, close_id, &footer, preview)
                    .await?;
                drop(permit_creation(&state, &sessions).await?);
            }
            if deadline.is_some_and(|d| d <= Instant::now()) {
                return Err(Closed.into());
            }
            Ok((deployment, expires, deadline, url))
        }
        .await;
        let (deployment, expires, deadline, url) = match activate {
            Ok(active) => active,
            Err(error) => {
                if let Some(key) = key {
                    let _ = shared_config::delete_settings(&pool, &["handoff_device"], &key).await;
                }
                session
                    .finish(&desktop.driver_bin, "요청을 취소했어요.")
                    .await;
                return Err(error);
            }
        };
        if let Some(deadline) = deadline {
            session.expires = expires;
            sessions.insert(hash, session, deadline);
        } else {
            driver::close(&desktop.driver_bin, &session.driver).await;
            return Ok(json!({"close_id":id}));
        }
        drop(deployment);
        Ok(json!({"url": url, "expires_at": expires}))
    })
    .await
    .map_err(|_| Unavailable)?;
    Ok(created
        .map(|body| (StatusCode::CREATED, Json(body)))
        .into_response())
}

async fn active_remote_cards(state: &AppState, desktop: &driver::Desktop) -> usize {
    let Ok(dir) = desktop.path(driver::CARDS) else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut hashes = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let name = entry.file_name();
        let Some(hash) = name.to_str() else {
            continue;
        };
        if hash.len() == 64 && hex::decode_to_slice(hash, &mut [0; 32]).is_ok() {
            hashes.push(hash.to_owned());
        }
    }
    let Some(pool) = state.pg_pool_ref() else {
        return hashes.len();
    };
    let mut count = 0;
    for hash in hashes {
        if !matches!(shared_config::remote_handoff(pool, &hash).await, Ok(None)) {
            count += 1;
        }
    }
    count
}

async fn active(
    State(state): State<AppState>,
    Extension(sessions): Extension<Sessions>,
) -> Json<Value> {
    let local = sessions.live().len();
    let remote = active_remote_cards(&state, &sessions.desktop).await;
    let viewing = usize::from(remote == 0 && sessions.desktop.viewing_active().await);
    Json(json!({"active": local + remote.max(viewing)}))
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

async fn named_host(mut base: reqwest::Url, desktop: &driver::Desktop) -> String {
    if let Some(url::Host::Ipv4(ip)) = base.host()
        && crate::cluster_join::is_tailnet_ip(ip.into())
        && let Some(name) = desktop.backend.tailnet_name().await
    {
        let _ = base.set_host(Some(&name));
    }
    base.as_str().trim_end_matches('/').to_owned()
}

async fn card_origin(
    state: &AppState,
    pool: &sqlx::PgPool,
    desktop: &driver::Desktop,
) -> Option<String> {
    let cluster = &state.config.cluster;
    let nodes = node_registry::list_worker_nodes(pool, cluster.lease_ttl_secs).await;
    let nodes = nodes.unwrap_or_default();
    let hub = node_registry::online_hub(&nodes)
        .and_then(|node| node["instance_id"].as_str())
        .filter(|id| Some(*id) != state.cluster_instance_id.as_deref());
    match hub {
        Some(id) => cluster
            .nodes
            .get(id)?
            .trusted_forward_origin
            .as_deref()
            .and_then(tailnet_url)
            .map(|url| url.origin().ascii_serialization()),
        None => Some(named_host(link_origin(state)?, desktop).await),
    }
}

async fn open_screen(
    state: State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    sessions: Extension<Sessions>,
    Path(id): Path<String>,
) -> Result<Response, HandoffError> {
    let hash = secret_hash(&id).ok_or(Closed)?;
    if sessions.live().contains_key(&hash) {
        return frame(state, peer, headers, sessions, Path(id)).await;
    }
    let forwarded = forwarding::is_forwarded_request(&headers);
    let socket = peer.as_ref().map(|Extension(ConnectInfo(peer))| *peer);
    let device = if forwarded && from_peer_server(&state, &headers, socket).await {
        None
    } else {
        let peer = direct_peer(&headers, peer)?;
        if !is_tailnet_peer(Some(peer)) {
            return Err(Forbidden);
        }
        Some(peer.ip().to_canonical().to_string())
    };
    let pool = state.pg_pool_ref().ok_or(Unavailable)?;
    let card = shared_config::remote_handoff(pool, &hash)
        .await?
        .ok_or(Closed)?;
    if let Some(device) = device
        && !shared_config::bind_remote_handoff(pool, &hash, &device).await?
    {
        return Err(HandoffError::OtherDevice);
    }
    let context = forwarding::ForwardCallerContext::from(&*state);
    let local = context.cluster_instance_id.as_deref();
    let owner = card[3].as_str().or(local);
    if let Err(refused) = forwarding::enforce_receiver_fence(&headers, owner, local) {
        return Ok(refused.into_response());
    }
    let offline = || {
        driver::failed(
            "작업하던 컴퓨터에 연결하지 못했어요. 꺼져 있거나 네트워크가 끊겼어요.",
            "Could not reach the computer with this window. It may be off or offline.",
        )
    };
    let result = match forwarding::resolve_forward_target(&context, owner, pool).await {
        ForwardResolution::Local => open_here(state.0.clone(), sessions.0, hash.clone()).await,
        ForwardResolution::Unavailable { .. } => offline(),
        ForwardResolution::Forward(node) => {
            let path = format!("/api/handoff/{id}/screen");
            match forwarding::trusted_request(&context, &node, reqwest::Method::POST, &path) {
                Ok(request) => {
                    let request = request.timeout(forwarding::SCREEN_OPEN_TIMEOUT);
                    let reply =
                        forwarding::forward_json_response(request, "handoff-screen", &node).await;
                    if reply.1["may_have_delivered"] == false {
                        offline()
                    } else {
                        reply
                    }
                }
                Err(_) => offline(),
            }
        }
    };
    let (status, Json(mut body)) = result;
    if !forwarded
        && driver::needs_agent(&body)
        && let Ok(Some(_)) = shared_config::remote_handoff(pool, &hash).await
    {
        body["agent_notified"] = json!(ask_to_prepare(&state, &card, &body).await);
    }
    Ok((status, Json(body)).into_response())
}

async fn open_here(state: AppState, sessions: Sessions, hash: String) -> Reply {
    let asked = Instant::now();
    let limit = asked + forwarding::SCREEN_OPEN_TIMEOUT - std::time::Duration::from_secs(3);
    let opening_guard = sessions.desktop.begin_open();
    let opening = async move {
        let _opening = opening_guard;
        let waited = tokio::time::timeout_at(limit, sessions.desktop.cards.lock()).await;
        let mut cards = waited.map_err(|_| driver::still_preparing())?;
        if let Some(same) = cards
            .last
            .as_ref()
            .filter(|o| o.hash == hash && o.at >= asked)
        {
            return same.result.clone();
        }
        if asked.elapsed().as_secs() >= 10 {
            return Err(driver::still_preparing());
        }
        permit_open(&state, &sessions)
            .await
            .map_err(HandoffError::reply)?;
        let pool = state.pg_pool_ref().ok_or(Unavailable.reply())?;
        let card = shared_config::remote_handoff(pool, &hash).await;
        if card.map_err(|_| Unavailable.reply())?.is_none() {
            return Err(Closed.reply());
        }
        let connecting = cards
            .last
            .as_ref()
            .filter(|o| o.hash != hash && o.result.is_ok());
        if let Some(at) = connecting.map(|o| o.at) {
            tokio::time::sleep_until(at + std::time::Duration::from_secs(5)).await;
        }
        permit_open(&state, &sessions)
            .await
            .map_err(HandoffError::reply)?;
        let result = sessions.desktop.open(&hash, limit, &mut cards).await;
        cards.last = Some(driver::Opened {
            hash,
            at: Instant::now(),
            result: result.clone(),
        });
        result
    };
    match tokio::spawn(opening).await {
        Ok(Ok(body)) => (StatusCode::OK, Json(body)),
        Ok(Err(refused)) => refused,
        Err(_) => Unavailable.reply(),
    }
}

async fn ask_to_prepare(state: &AppState, card: &Value, failure: &Value) -> bool {
    let (Some(agent), mut payload) = (card[0].as_str(), card[1].clone()) else {
        return false;
    };
    let reason = failure["message"].as_str().unwrap_or_default();
    payload["origin_id"] = json!(format!(
        "handoff:{}",
        hex::encode(rand::random::<[u8; 32]>())
    ));
    payload["text"] = json!(format!(
        "[도움 요청 · 화면 열기 실패] {reason}\n사용자가 화면을 열지 못했어요. 같은 창과 작업 공간을 다시 준비하면 카드의 ‘화면 열기’가 그대로 됩니다. 창이 바뀌었으면 이 카드를 --close로 닫고 새로 요청해 주세요."
    ));
    let raw = payload.to_string().into();
    let caller = HumanInputCaller::CompletedHandoff;
    let target = Path(agent.to_owned());
    let sent = deliver_turn_input(
        caller.into(),
        State(state.clone()),
        target,
        HeaderMap::new(),
        raw,
    );
    resume_status(sent.await, &payload["channel_id"]).0 == "delivered"
}

async fn frame(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Extension(sessions): Extension<Sessions>,
    Path(id): Path<String>,
) -> Result<Response, HandoffError> {
    let (hash, device, mut session) = open(&sessions, &id, &headers, peer, true).await?;
    let capture = session.capture.as_ref().ok_or(Closed)?;
    let frame = capture.frames.borrow().clone()?;
    let (width, height) = frame.native;
    capture.displayed.send_replace(frame.native);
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
        return Err(Forbidden);
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok());
        host.zip(origin.to_str().ok())
            .and_then(|(host, origin)| matching_origin(host, origin))
            .ok_or(Forbidden)?;
    }
    let (_, _, mut session) = open(&sessions, &id, &headers, peer, false).await?;
    let capture = session.capture.as_ref().ok_or(Closed)?;
    let frames = capture.frames.subscribe();
    let displayed = capture.displayed.clone();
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
                return Err(BadRequest);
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
            _ => return Err(BadRequest),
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
    let Json(input) = body.map_err(|_| BadRequest)?;
    let session = &mut *session;
    let capture = session.capture.as_mut().ok_or(Closed)?;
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
    let result = driver::input(&sessions.desktop.driver_bin, tool, args, frames).await;
    if matches!(result, Err(HandoffError::WindowClosed)) {
        capture.stop(HandoffError::WindowClosed);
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
) -> Result<Json<Value>, HandoffError> {
    let device = viewing_device(&headers, peer)?;
    complete(state, sessions, id, Some(device), device.to_string()).await
}

async fn complete(
    state: AppState,
    sessions: Sessions,
    id: String,
    device: Option<IpAddr>,
    source: String,
) -> Result<Json<Value>, HandoffError> {
    tokio::spawn(async move {
        let hash = secret_hash(&id).ok_or(Closed)?;
        let _guard = match device {
            None => Some(sessions.desktop.cards.lock().await),
            Some(_) => None,
        };
        let mut live = sessions.lock(&hash).await;
        if let Some(session) = &live
            && (device.is_none() || session.device != device)
        {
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
                let key = format!("{hash}:{source}");
                let claim_key = shared_config::Setting("handoff_device", &key);
                let claim = shared_config::claim_handoff_device(pool, &key)
                    .await?
                    .ok_or(Closed)?;
                let mut card: Value = serde_json::from_str(&claim).map_err(|_| Unavailable)?;
                let agent = card[0].as_str().ok_or(Unavailable)?.to_owned();
                let payload = card[1].clone();
                let caller = HumanInputCaller::CompletedHandoff;
                let target = Path(agent);
                let headers = HeaderMap::new();
                let raw = payload.to_string().into();
                let send =
                    deliver_turn_input(caller.into(), State(state.clone()), target, headers, raw)
                        .await;
                let retryable = send.0.is_server_error();
                let outcome = resume_status(send, &payload["channel_id"]);
                if retryable && outcome.0 == "failed" {
                    card[2] = Value::Null;
                    claim_key.exchange(pool, &claim, &card.to_string()).await?;
                    return Err(Unavailable);
                }
                if !shared_config::finish_handoff_device(pool, &key, &claim).await? {
                    return Err(Closed);
                }
                Some(outcome)
            }
        };
        if let Some(session) = &mut live {
            session.resume.take();
            session
                .finish(&sessions.desktop.driver_bin, "요청이 끝났어요.")
                .await;
            sessions.remove(&hash);
        }
        let (status, error) = result.ok_or(Closed)?;
        let body = json!({"ok": true, "resume_status": status, "resume_error": error});
        Ok(Json(body))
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
    let Json(Close { agent_id, id }) = body.map_err(|_| BadRequest)?;
    let hash = secret_hash(&id).ok_or(BadRequest)?;
    tokio::spawn(async move {
        let _guard = sessions.desktop.cards.lock().await;
        let live = sessions.lock(&hash).await;
        if let Some(session) = &live
            && !matches!(&session.resume, Some(ResumeTarget::Human(agent, _)) if *agent == agent_id)
        {
            return Err(Forbidden);
        }
        let pool = state.pg_pool_ref().ok_or(Unavailable)?;
        shared_config::forget_handoff_device(pool, &hash, &agent_id).await?;
        if let Some(mut session) = live {
            session.resume.take();
            session
                .finish(&sessions.desktop.driver_bin, "이제 필요 없어요.")
                .await;
            sessions.remove(&hash);
        }
        Ok(Json(json!({"ok": true})).into_response())
    })
    .await
    .map_err(|_| Unavailable)?
}
