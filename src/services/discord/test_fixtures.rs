//! Discord runtime test fixtures shared by the crate's tests.

#[cfg(unix)]
use super::tmux;
pub use super::tmux_watcher_registry::TestOverrideGuard;
use super::{Arc, ChannelId, SharedData, TmuxWatcherHandle, tmux_watcher_now_ms};
#[cfg(unix)]
use super::{ProviderKind, queue_dispatch, serenity, shared_state};

#[cfg(unix)]
pub fn claim_cross_channel_tmux_watcher_for_high_risk_test(
    requested_channel_id: ChannelId,
    existing_channel_id: ChannelId,
    thread_parent_channel_id: Option<ChannelId>,
) {
    tmux::claim_cross_channel_tmux_watcher_for_test(
        requested_channel_id,
        existing_channel_id,
        thread_parent_channel_id,
    );
}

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

/// A real context whose REST calls go through `http` and whose shard dials `gateway_url`.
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
    shared.http.cached_serenity_ctx.set(context).unwrap();
    shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
}

#[cfg(unix)]
pub struct RestGuardForTest(pub(super) Option<shared_state::test_rest::Guard>);

#[cfg(unix)]
impl Drop for RestGuardForTest {
    fn drop(&mut self) {
        drop(self.0.take());
    }
}

#[cfg(unix)]
pub fn rest_for_test(http: Arc<serenity::Http>) -> RestGuardForTest {
    RestGuardForTest(Some(shared_state::test_rest::install(http)))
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

pub fn register_resume_watcher_for_tests(
    shared: &SharedData,
    channel_id: ChannelId,
    tmux_session_name: &str,
) {
    shared.tmux_watchers.insert(
        channel_id,
        TmuxWatcherHandle {
            tmux_session_name: tmux_session_name.to_string(),
            output_path: format!("/runtime/{tmux_session_name}.jsonl"),
            paused: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            resume_offset: Arc::new(std::sync::Mutex::new(None)),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            pause_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            turn_delivered: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            last_heartbeat_ts_ms: Arc::new(
                std::sync::atomic::AtomicI64::new(tmux_watcher_now_ms()),
            ),
        },
    );
}

pub fn resume_owner_channel_for_tests(
    shared: &SharedData,
    tmux_session_name: &str,
) -> Option<ChannelId> {
    shared
        .tmux_watchers
        .owner_channel_for_tmux_session(tmux_session_name)
}

#[cfg(unix)]
pub async fn revoke_notice_author_for_test(shared: &SharedData) {
    shared.settings.write().await.allowed_user_ids.clear();
}

// Keep the parent fixture path available to tests on every platform.
#[cfg(not(unix))]
const _: fn(&SharedData, &str) -> Option<ChannelId> = super::resume_owner_channel_for_tests;

/// Moves a file's mtime into the past so any rewrite is visible as an mtime change.
pub fn age_file(path: &std::path::Path, secs: i64) {
    let at = chrono::Utc::now().timestamp() - secs;
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(at, 0)).unwrap();
}

/// Bytes and mtime of a durable record; `None` when it does not exist.
pub fn fingerprint(path: &std::path::Path) -> Option<(Vec<u8>, std::time::SystemTime)> {
    let bytes = std::fs::read(path).ok()?;
    Some((bytes, std::fs::metadata(path).ok()?.modified().ok()?))
}

/// Hands `channel`'s input to its V2 owner: one front an attempt carries and, when `waiting`, one
/// input behind it. The V1 queue stays empty.
pub async fn v2_attempted_front(
    shared: &SharedData,
    provider: &crate::services::provider::ProviderKind,
    channel: ChannelId,
    waiting: bool,
) {
    use crate::services::turn_orchestrator::{PendingQueueItem, QueuePersistenceContext, v2_queue};
    let (mailboxes, hash) = shared.queue_fixture_parts();
    let handle = mailboxes.handle(channel);
    let context = QueuePersistenceContext::new(provider, hash, None);
    let (path, namespace) = v2_queue(&context, channel).unwrap();
    handle.v2_adopt(path, namespace).await.unwrap();
    let item = |id: u64| -> PendingQueueItem {
        serde_json::from_value(serde_json::json!({"author_id": 7, "message_id": id,
            "channel_id": channel.get(), "source_message_ids": [id],
            "queued_generation": 1, "text": format!("queued {id}")}))
        .unwrap()
    };
    // Clear of `channel + 1`, which fixtures use as the active turn's message.
    let (front, behind) = (item(channel.get() + 101), item(channel.get() + 102));
    let attempt = serde_json::json!({"nonce": "front", "provider": provider.as_str(),
        "target": {"host": "tmux", "owner": "front", "root": "/test", "execution_nonce": "e"},
        "source": {"kind": "pre_source", "expected_session_id": null,
            "expected_transcript": null, "binding_watermark": null}});
    let attempted = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        owner
            .enqueue_fixture(&front)
            .map_err(|e| format!("{e:?}"))?;
        let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
        owner.reserve_unit(attempt, |item| Some((String::new(), item.text.clone())))?;
        if !waiting {
            return Ok(true);
        }
        owner.enqueue_fixture(&behind).map_err(|e| format!("{e:?}"))
    });
    assert_eq!(attempted.await, Ok(true));
}

/// Writes `state` as a row file without its finalizer id, so the writing loader rewrites it.
pub(in crate::services::discord) fn seed_backfill_row(
    state: &super::inflight::InflightTurnState,
) -> std::path::PathBuf {
    let root = crate::services::discord::runtime_store::discord_inflight_root().unwrap();
    let provider =
        crate::services::provider::ProviderKind::from_str_or_unsupported(&state.provider);
    let path =
        crate::services::discord::inflight::inflight_state_path(&root, &provider, state.channel_id);
    let mut raw = serde_json::to_value(state).unwrap();
    raw.as_object_mut().unwrap().remove("finalizer_turn_id");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    age_file(&path, 3_600);
    path
}

pub(in crate::services::discord) mod discord_http;
