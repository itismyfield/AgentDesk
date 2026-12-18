use super::*;
use crate::services::discord::inflight::{
    InflightTurnIdentity, inflight_runtime_root, load_inflight_state, save_inflight_state,
};
use std::sync::Mutex;
use tracing_subscriber::fmt::MakeWriter;

pub const WARN_EVENT: &str = "watcher_stream_progress_terminal_rejected";
pub const TRAILING_BODY: &str = "후속 응답 B를 표시합니다.";
pub const PLACEHOLDER_MSG: u64 = 5_191_002;
pub const SERVER_MSG: u64 = 5_191_999;

#[derive(Clone)]
struct CapturingWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturingWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    #[rustfmt::skip]
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

#[rustfmt::skip]
impl<'a> MakeWriter<'a> for CapturingWriter {
    type Writer = CapturingWriter;
    fn make_writer(&'a self) -> Self::Writer { self.clone() }
}

pub struct RootGuard {
    previous: Option<std::ffi::OsString>,
    pub root: tempfile::TempDir,
}

#[rustfmt::skip]
impl Drop for RootGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(v) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", v) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

pub fn isolate_root() -> (std::sync::MutexGuard<'static, ()>, RootGuard) {
    let env_lock = crate::config::shared_test_env_lock();
    let lock = env_lock.lock().unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::tempdir().expect("runtime root");
    let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", root.path()) };
    (lock, RootGuard { previous, root })
}

/// Captures WARN around the whole current-thread `block_on`, not just future construction,
/// and returns the rejection lines it observed.
#[rustfmt::skip]
pub fn capture_warns(body: impl std::future::Future<Output = ()>) -> Vec<String> {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt().with_max_level(tracing::Level::WARN)
        .with_ansi(false).without_time()
        .with_writer(CapturingWriter(buffer.clone())).finish();
    crate::logging::test_capture::pin_callsite_interest();
    tracing::subscriber::with_default(subscriber, || {
        tokio::runtime::Builder::new_current_thread().enable_all().build()
            .expect("current-thread runtime").block_on(body);
    });
    String::from_utf8(buffer.lock().unwrap().clone()).expect("utf8 log")
        .lines().filter(|line| line.contains(WARN_EVENT)).map(str::to_owned).collect()
}

pub struct Fixture {
    pub provider: ProviderKind,
    pub channel: ChannelId,
    pub tmux: String,
    pub output_path: String,
    pub identity: InflightTurnIdentity,
    pub nonce: Option<String>,
}

impl Fixture {
    pub fn path(&self) -> std::path::PathBuf {
        inflight_runtime_root()
            .expect("inflight root")
            .join(self.provider.as_str())
            .join(format!("{}.json", self.channel.get()))
    }
}

#[rustfmt::skip]
pub fn seed_row(root: &std::path::Path, case: u64) -> Fixture {
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(5_191_000_000 + case);
    let tmux = format!("agentdesk-5191-fixture-{case}");
    let output_path = root.join(format!("fixture-{case}.jsonl")).to_string_lossy().into_owned();
    std::fs::write(&output_path, b"").expect("fixture transcript");
    let row = InflightTurnState::new(
        provider.clone(), channel.get(), None, 1, 5_191_001, PLACEHOLDER_MSG,
        "시험 입력".to_string(), None, Some(tmux.clone()), Some(output_path.clone()), None, 0,
    );
    save_inflight_state(&row).expect("seed row");
    let identity = InflightTurnIdentity::from_state(&row);
    Fixture { provider, channel, tmux, output_path, identity, nonce: row.turn_nonce }
}

pub struct Recorder {
    pub bodies: Arc<Mutex<Vec<String>>>,
    pub visible: Arc<Mutex<std::collections::BTreeMap<u64, String>>>,
    pub terminal_gate: Arc<tokio::sync::Notify>,
    pub http: Arc<serenity::Http>,
    pub server: tokio::task::AbortHandle,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[rustfmt::skip]
pub async fn recorder_for_cycle(channel: ChannelId, delete_ok: bool, cycle: bool) -> Recorder {
    use axum::body::Bytes;
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    use axum::{Json, Router, routing::any};
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let captured_bodies = bodies.clone();
    let visible = Arc::new(Mutex::new(std::collections::BTreeMap::new()));
    let captured_visible = visible.clone();
    let terminal_gate = Arc::new(tokio::sync::Notify::new());
    let captured_gate = terminal_gate.clone();
    let next_id = Arc::new(std::sync::atomic::AtomicU64::new(SERVER_MSG));
    let channel_text = channel.get().to_string();
    let app = Router::new().fallback(any(move |method: Method, uri: Uri, body: Bytes| {
        let (channel_text, bodies) = (channel_text.clone(), captured_bodies.clone());
        let (visible, terminal_gate, next_id) =
            (captured_visible.clone(), captured_gate.clone(), next_id.clone());
        async move {
            let payload: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            if method == Method::DELETE {
                if delete_ok {
                    if let Some(id) = uri.path().rsplit('/').next().and_then(|id| id.parse().ok()) {
                        visible.lock().unwrap().remove(&id);
                    }
                }
                let status = if delete_ok { StatusCode::NO_CONTENT }
                    else { StatusCode::INTERNAL_SERVER_ERROR };
                return (status, String::new()).into_response();
            }
            if let Some(content) = payload["content"].as_str() {
                bodies.lock().unwrap().push(content.to_owned());
                if content.encode_utf16().count() > 2000 {
                    return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
                        "code": 50035, "message": "Invalid Form Body",
                        "errors": {"content": {"_errors": [{"code": "BASE_TYPE_MAX_LENGTH",
                            "message": "Must be 2000 or fewer in length."}]}}
                    }))).into_response();
                }
            }
            if cycle && method == Method::POST
                && payload["content"].as_str().is_some_and(|body| body.contains("ADK5833-final")) {
                terminal_gate.notified().await;
            }
            let id = if method == Method::POST && cycle {
                next_id.fetch_add(1, Ordering::AcqRel)
            } else if method == Method::PATCH && cycle {
                uri.path().rsplit('/').next().and_then(|id| id.parse().ok()).unwrap_or(SERVER_MSG)
            } else { SERVER_MSG };
            if let Some(content) = payload["content"].as_str() {
                visible.lock().unwrap().insert(id, content.to_owned());
            }
            Json(serde_json::json!({
                "id": id.to_string(), "channel_id": channel_text,
                "content": payload["content"],
                "author": {"id":"1","username":"t","discriminator":"0001","avatar":null},
                "timestamp":"2026-09-09T00:00:00+00:00", "edited_timestamp":null,
                "tts":false, "mention_everyone":false, "mentions":[], "mention_roles":[],
                "attachments":[], "embeds":[], "pinned":false, "type":0
            })).into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Recorder { bodies, visible, terminal_gate, http, server: server.abort_handle() }
}

pub fn seed_recovered_row(root: &std::path::Path, case: u64) -> (Fixture, InflightTurnState) {
    let mut fx = seed_row(root, case);
    let mut row = load_inflight_state(&fx.provider, fx.channel.get()).unwrap();
    std::fs::remove_file(fx.path()).unwrap();
    fx.provider = ProviderKind::Codex;
    row.provider = fx.provider.as_str().to_owned();
    fx.tmux = format!("native-5927-{}", uuid::Uuid::new_v4().simple());
    row.tmux_session_name = Some(fx.tmux.clone());
    row.current_msg_id = 0;
    row.current_msg_len = 3;
    row.turn_source = crate::services::discord::inflight::TurnSource::ExternalInput;
    row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::CodexTui);
    row.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::SessionBoundRelay);
    row.set_restart_mode(crate::domain::lifecycle::InflightRestartMode::DrainRestart);
    row.turn_nonce = Some("recovered-original-5833".into());
    row.injected_prompt_message_id = Some(row.user_msg_id);
    save_inflight_state(&row).unwrap();
    fx.identity = InflightTurnIdentity::from_state(&row);
    (fx, row)
}
