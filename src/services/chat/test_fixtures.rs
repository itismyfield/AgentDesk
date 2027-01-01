#[cfg(unix)]
pub use super::catch_up::{catch_up_missed_messages, classification_order_tests};
use super::{Arc, ChannelId, SharedData};
#[cfg(unix)]
use super::{ProviderKind, queue_dispatch, serenity};
use crate::services::chat::outbound::bot_http;

#[cfg(unix)]
pub type GatewayEvent = for<'a> fn(
    &'a serenity::Context,
    &'a serenity::FullEvent,
    &'a super::Data,
) -> futures::future::BoxFuture<'a, Result<(), super::Error>>;

#[cfg(unix)]
pub type CommandPanel = for<'a> fn(
    &'a serenity::Context,
    &'a serenity::ComponentInteraction,
    &'a super::Data,
    &'a str,
) -> futures::future::BoxFuture<'a, Result<(), super::Error>>;

#[cfg(unix)]
pub fn input_mailbox_for_test(
    shared: &SharedData,
    channel: u64,
) -> crate::services::turn_orchestrator::ChannelMailboxHandle {
    shared.mailbox(ChannelId::new(channel))
}

#[cfg(unix)]
pub const BOT_ID: u64 = 940_487_400_000_003;

#[cfg(unix)]
pub fn discord_user_json(id: u64, name: &str, bot: bool) -> serde_json::Value {
    serde_json::json!({
        "id": id.to_string(),
        "username": name,
        "discriminator": "0",
        "global_name": null,
        "avatar": null,
        "bot": bot,
        "system": false,
        "mfa_enabled": false,
        "banner": null,
        "accent_color": null,
        "locale": null,
        "verified": null,
        "email": null,
        "flags": 0,
        "premium_type": 0,
        "public_flags": 0,
        "member": null,
        "primary_guild": null,
        "avatar_decoration_data": null,
        "collectibles": null
    })
}

#[cfg(unix)]
struct NoopFramework;

#[cfg(unix)]
#[async_trait::async_trait]
impl serenity::framework::Framework for NoopFramework {
    async fn dispatch(&self, _ctx: serenity::Context, _event: serenity::FullEvent) {}
}

#[cfg(unix)]
pub async fn serenity_context(proxy: String, gateway_url: String) -> serenity::Context {
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build(),
    );
    gateway_context_for_test(http, gateway_url).await
}

#[cfg(unix)]
pub async fn gateway_context_for_test(
    http: Arc<serenity::Http>,
    gateway_url: String,
) -> serenity::Context {
    let cache = Arc::new(serenity::cache::Cache::new());
    let mut ready: serenity::ReadyEvent = serde_json::from_value(serde_json::json!({
        "v": 10,
        "user": discord_user_json(BOT_ID, "queue-bot", true),
        "guilds": [],
        "session_id": "queue-wake-e2e",
        "resume_gateway_url": gateway_url,
        "shard": [0, 1],
        "application": {"id": BOT_ID.to_string(), "flags": 0}
    }))
    .expect("ready fixture");
    cache.update(&mut ready);

    let data = Arc::new(tokio::sync::RwLock::new(serenity::prelude::TypeMap::new()));
    let ws_url = Arc::new(tokio::sync::Mutex::new(gateway_url));
    let framework: Arc<dyn serenity::framework::Framework> = Arc::new(NoopFramework);
    let (manager, _manager_result) =
        serenity::gateway::ShardManager::new(serenity::gateway::ShardManagerOptions {
            data: data.clone(),
            event_handlers: vec![],
            raw_event_handlers: vec![],
            framework: Arc::new(std::sync::OnceLock::from(framework)),
            shard_index: 0,
            shard_init: 0,
            shard_total: 1,
            ws_url: ws_url.clone(),
            cache: cache.clone(),
            http: http.clone(),
            intents: serenity::GatewayIntents::DIRECT_MESSAGES
                | serenity::GatewayIntents::MESSAGE_CONTENT,
            presence: None,
        });
    let shard = serenity::gateway::Shard::new(
        ws_url,
        "test-token",
        serenity::model::gateway::ShardInfo {
            id: serenity::ShardId(0),
            total: 1,
        },
        serenity::GatewayIntents::DIRECT_MESSAGES | serenity::GatewayIntents::MESSAGE_CONTENT,
        None,
    )
    .await
    .expect("test shard");
    let runner = serenity::gateway::ShardRunner::new(serenity::gateway::ShardRunnerOptions {
        data: data.clone(),
        event_handlers: vec![],
        raw_event_handlers: vec![],
        framework: Some(Arc::new(NoopFramework)),
        manager,
        shard,
        cache: cache.clone(),
        http: http.clone(),
    });

    serenity::Context {
        data,
        shard: serenity::ShardMessenger::new(&runner),
        shard_id: serenity::ShardId(0),
        http,
        cache,
    }
}

#[cfg(unix)]
pub fn ready_gateway_for_test(shared: &SharedData, context: serenity::Context) {
    shared
        .http
        .gateway
        .set(bot_http::connection(context))
        .ok()
        .unwrap();
    shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
}

#[cfg(unix)]
pub struct RestGuardForTest(pub(super) Option<crate::services::chat::state::test_rest::Guard>);

#[cfg(unix)]
impl Drop for RestGuardForTest {
    fn drop(&mut self) {
        drop(self.0.take());
    }
}

#[cfg(unix)]
pub fn rest_for_test(http: Arc<serenity::Http>) -> RestGuardForTest {
    RestGuardForTest(Some(crate::services::chat::state::test_rest::install(http)))
}

#[cfg(unix)]
pub fn input_queue_path_for_test(shared: &SharedData, channel: u64) -> std::path::PathBuf {
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(channel);
    let context = queue_dispatch::persistence_context(shared, &provider, channel);
    crate::services::turn_orchestrator::v2_queue(&context, channel)
        .unwrap()
        .0
}

pub fn fingerprint(path: &std::path::Path) -> Option<(Vec<u8>, std::time::SystemTime)> {
    let bytes = std::fs::read(path).ok()?;
    Some((bytes, std::fs::metadata(path).ok()?.modified().ok()?))
}

pub async fn v2_attempted_front(
    shared: &SharedData,
    provider: &crate::domain::provider::ProviderKind,
    channel: ChannelId,
    waiting: bool,
) {
    use crate::services::turn_orchestrator::test_support::queue_item;
    use crate::services::turn_orchestrator::{PendingQueueItem, QueuePersistenceContext, v2_queue};
    let (mailboxes, hash) = shared.queue_fixture_parts();
    let handle = mailboxes.handle(channel);
    let context = QueuePersistenceContext::new(provider, hash, None);
    let (path, namespace) = v2_queue(&context, channel).unwrap();
    handle.v2_adopt(path, namespace).await.unwrap();
    let item = |id: u64| -> PendingQueueItem {
        queue_item(channel.get(), id, 7, 1, format!("queued {id}"))
    };
    let (front, behind) = (item(channel.get() + 101), item(channel.get() + 102));
    let attempt = serde_json::json!({"nonce": "front", "provider": provider.as_str(),
        "target": {"host": "tmux", "owner": format!("front-{channel}"), "root": "/test", "execution_nonce": "e"},
        "source": {"kind": "pre_source", "expected_session_id": null,
            "expected_transcript": null, "binding_watermark": null}});
    let attempted = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        owner
            .enqueue_fixture(&front)
            .map_err(|e| format!("{e:?}"))?;
        let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
        let key = owner.reserve_unit(attempt, |item| Some((String::new(), item.text.clone())))?;
        drop(owner.arm(&key, u64::MAX - 60_000)?);
        if !waiting {
            return Ok(true);
        }
        owner.enqueue_fixture(&behind).map_err(|e| format!("{e:?}"))
    });
    assert_eq!(attempted.await, Ok(true));
}

#[cfg(unix)]
#[path = "../discord/test_fixtures/archive_tests.rs"]
pub mod archive_tests;
#[path = "../discord/test_fixtures/discord_http.rs"]
pub mod discord_http;

#[derive(Clone, Default)]
pub struct LogSink(pub Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogSink {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[cfg(unix)]
pub mod recorder {
    use axum::body::Bytes;
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    use poise::serenity_prelude::{Http, HttpBuilder};
    use std::sync::{Arc, Mutex};
    pub struct Recorder {
        pub http: Arc<Http>,
        pub port: u16,
        calls: Arc<Mutex<Vec<String>>>,
        server: tokio::task::AbortHandle,
    }

    pub type Answer = Arc<dyn Fn(&Method, &str) -> Option<serde_json::Value> + Send + Sync>;
    pub type StatusAnswer =
        Arc<dyn Fn(&Method, &Uri) -> Option<(StatusCode, serde_json::Value)> + Send + Sync>;

    impl Recorder {
        pub async fn start() -> Self {
            Self::start_with(Arc::new(|_: &Method, _: &str| None)).await
        }

        pub async fn start_with(answer: Answer) -> Self {
            Self::start_with_status(Arc::new(move |method, uri| {
                answer(method, uri.path()).map(|body| (StatusCode::OK, body))
            }))
            .await
        }

        pub async fn start_with_status(answer: StatusAnswer) -> Self {
            let calls: Arc<Mutex<Vec<String>>> = Arc::default();
            let recorded = calls.clone();
            let app = axum::Router::new().fallback(axum::routing::any(
            move |method: Method, uri: Uri, body: Bytes| {
                let (recorded, answer) = (recorded.clone(), answer.clone());
                async move {
                    let body = String::from_utf8_lossy(&body);
                    let call = format!("{method} {} {body}", uri.path());
                    recorded.lock().unwrap().push(call);
                    if method == Method::DELETE {
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    if let Some((status, body)) = answer(&method, &uri) {
                        return (status, axum::Json(body)).into_response();
                    }
                    axum::Json(serde_json::json!({
                        "id": "900001", "channel_id": "1", "content": "",
                        "author": {"id": "1", "username": "t", "discriminator": "0001", "avatar": null},
                        "timestamp": "2026-10-02T00:00:00+00:00", "edited_timestamp": null,
                        "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
                        "attachments": [], "embeds": [], "pinned": false, "type": 0
                    }))
                    .into_response()
                }
            },
        ));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let http = HttpBuilder::new("test-token")
                .proxy(format!("http://127.0.0.1:{port}"))
                .ratelimiter_disabled(true)
                .build();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let server = server.abort_handle();
            let http = Arc::new(http);
            Self {
                http,
                port,
                calls,
                server,
            }
        }

        pub fn take(&self) -> Vec<String> {
            std::mem::take(&mut *self.calls.lock().unwrap())
        }
    }

    impl Drop for Recorder {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    pub fn api_child(test: &str, crate_name: &str) -> bool {
        const CHILD: &str = "ADK_ADMIN_HOST_GUARD_API_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let test = test
            .strip_prefix(crate_name)
            .and_then(|name| name.strip_prefix("::"))
            .unwrap_or(test);
        let exe = std::env::current_exe().expect("test binary");
        let output = std::process::Command::new(exe)
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .expect("child test run");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let passed = output.status.success() && stdout.contains("1 passed");
        assert!(passed, "{stderr}\n{stdout}");
        false
    }
}

#[cfg(unix)]
use crate::services::{
    agent_protocol::RuntimeHandoffKind, session_host::session_fixture_tests::NODE,
};
#[cfg(unix)]
pub struct HostedReadyChannel {
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    _admission: crate::services::hosted_admission::ForcedAdmission,
    _owned: crate::services::tui_o::cutover::test_override::ChannelsGuard,
    _writer: crate::services::hosted_launch::WriterAcceptsGuard,
    _intake: crate::services::tui_o::cutover::intake_route::test_probe::ProbeGuard,
}

#[cfg(unix)]
impl HostedReadyChannel {
    pub fn claude(channel: u64) -> Self {
        Self::claude_many(&[channel])
    }

    pub fn codex(channel: u64) -> Self {
        Self::codex_on(channel, NODE)
    }

    pub fn codex_on(channel: u64, node: &str) -> Self {
        Self::new(&[channel], RuntimeHandoffKind::CodexTui, node)
    }

    pub fn claude_many(channels: &[u64]) -> Self {
        Self::new(channels, RuntimeHandoffKind::ClaudeTui, NODE)
    }

    fn new(channels: &[u64], kind: RuntimeHandoffKind, node: &str) -> Self {
        use crate::services::hosted_admission::{Admission, force_for_test};
        let root = crate::config::runtime_root().expect("isolated fixture root");
        let (store, era) = crate::services::hosted_launch::o_store_for_test(&root, channels);
        for &channel in channels {
            let mut seeded = match store.open_channel(&era, channel).unwrap() {
                Some(seeded) => seeded,
                None => {
                    store
                        .init_fixture_channel(&crate::services::tui_o::store::Initialized {
                            initial_binding_seq: None,
                            policy_parent: None,
                            channel,
                            sources: Vec::new(),
                            initial_anchor: 1,
                            build_digest: "test".into(),
                            at: chrono::Utc::now(),
                        })
                        .unwrap();
                    store.open_channel(&era, channel).unwrap().unwrap()
                }
            };
            seeded.set_binding_checkpoint(1).unwrap();
        }
        let hosts: Vec<_> = channels.iter().map(|&channel| (channel, node)).collect();
        let owned: Vec<_> = channels.iter().map(|&channel| (channel, kind)).collect();
        let channels = channels.to_vec();
        let stop = root.join("fixture-admission-off");
        Self {
            _hosts: crate::config::session_hosts::force_for_test(Some(node), &hosts),
            _admission: force_for_test(Admission::new(true, Some(stop))),
            _owned: crate::services::tui_o::cutover::test_override::force_channels(&owned)
                .with_screen(),
            _writer: crate::services::hosted_launch::force_writer_accepts(Some(true)),
            _intake: crate::services::tui_o::cutover::intake_route::test_probe::answer_with(
                move |id| channels.contains(&id),
            ),
        }
    }
}

#[cfg(unix)]
pub use super::actions::config::{
    ModelPickerAction, build_model_picker_components_from_snapshot, model_picker_auto_mode,
    parse_model_picker_custom_id,
};
#[cfg(unix)]
pub use super::model_picker_interaction::persist_model_picker_notice;
