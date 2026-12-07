//! A rebind's atomic relay replacement as the actual idle scanner sees it.

use super::*;

const CHILD: &str = "ADK_IDLE_REPLACE_CHILD";

/// After a rebind replaces the relay the idle scanner restarts it at byte 0: the rebuilt
/// head an open row deferred is recovered, and the body delivered earlier is not resent.
#[tokio::test(start_paused = true)]
async fn idle_cursor_restarts_a_rebind_replaced_relay_at_zero() {
    if std::env::var_os(CHILD).is_none() {
        let name = "services::discord::session_relay_sink::tests::idle_replace_tests::idle_cursor_restarts_a_rebind_replaced_relay_at_zero";
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .expect("isolated scanner child must execute");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");
        return;
    }
    let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let dir = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        dir.path(),
    );
    let path = dir.path().join("relay.jsonl");
    let delivered = "{\"type\":\"system\",\"subtype\":\"init\"}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"delivered before the rebind\"}]}}\n";
    let rebuilt = "{\"type\":\"system\",\"subtype\":\"init\"}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"rebuilt\"}]}}\n";
    assert!(rebuilt.len() < delivered.len());
    let mut f = Dc1Fixture::start(&path, delivered.as_bytes(), true).await;
    let name = f.binding.expected_session_name.clone();
    let cursor = dc1_tick().await[&name];
    assert_eq!(
        cursor,
        (delivered.len() as u64, 0),
        "delivered bytes sit behind the cursor"
    );

    let mut row = inflight_for(&name, RelayOwnerKind::Watcher, false);
    row.channel_id = 58080001;
    inflight::save_inflight_state(&row).unwrap();
    let staged = format!("{}.rebuilt", path.display());
    std::fs::write(&staged, rebuilt).unwrap();
    super::super::super::recovery_engine::relay_output_replacements::note_relay_output_replaced(
        path.to_str().unwrap(),
    );
    std::fs::rename(&staged, &path).unwrap();
    assert_eq!(
        dc1_tick().await[&name],
        (0, 1),
        "the open row defers the rebuilt relay from byte 0"
    );

    inflight::clear_inflight_state(&ProviderKind::Claude, 58080001);
    DC1_GRACE.store(true, Ordering::Relaxed); // The next tick lands past the 10s grace.
    f.producer(true);
    dc1_tick().await;
    f.frame(0, rebuilt).await;
    assert!(
        f.rx.try_recv().is_err(),
        "the delivered body is never resent"
    );
    f.stop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn context_followup_chunks_p2_allowed_mentions_preserve_users() {
    use crate::services::discord::admin_host_guard::tests::Recorder;
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    use crate::services::discord::{Data, make_shared_data_for_tests_with_storage};
    use poise::serenity_prelude as serenity;
    use std::sync::Arc;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let api = Recorder::start().await;
    let (_, gateway, gateway_server) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let serenity_ctx = discord_mock::serenity_context_over(api.http.clone(), gateway).await;
    let (manager, _) =
        serenity::gateway::ShardManager::new(serenity::gateway::ShardManagerOptions {
            data: serenity_ctx.data.clone(),
            event_handlers: vec![],
            raw_event_handlers: vec![],
            framework: Arc::new(std::sync::OnceLock::new()),
            shard_index: 0,
            shard_init: 0,
            shard_total: 1,
            ws_url: Arc::new(tokio::sync::Mutex::new("ws://127.0.0.1:1".into())),
            cache: serenity_ctx.cache.clone(),
            http: api.http.clone(),
            intents: serenity::GatewayIntents::empty(),
            presence: None,
        });
    let data = Data {
        shared: make_shared_data_for_tests_with_storage(None),
        token: "test-token".into(),
        provider: crate::services::provider::ProviderKind::Claude,
    };
    let options =
        poise::FrameworkOptions::<Data, crate::services::discord::formatting::Error>::default();
    let command = poise::Command::<Data, crate::services::discord::formatting::Error>::default();
    let command_tree = [&command];
    let message = discord_mock::user_message(741_900, "test command");
    let invocation_data: tokio::sync::Mutex<Box<dyn std::any::Any + Send + Sync>> =
        tokio::sync::Mutex::new(Box::new(()));
    let ctx = poise::Context::Prefix(poise::PrefixContext {
        msg: &message,
        content_start: 0,
        invoked_command_name: "test",
        args: "",
        framework: poise::FrameworkContext {
            serenity_context: &serenity_ctx,
            options: &options,
            user_data: &data,
            shard_manager: &manager,
        },
        command_tree: &command_tree,
        invocation_data: &invocation_data,
        trigger: poise::MessageDispatchTrigger::MessageCreate,
        __non_exhaustive: (),
    });
    let content = "<@1234> @everyone @here <@&5678> 한글\n".repeat(100);
    let chunks = crate::domain::message_split::split_message(&content);
    assert!(chunks.len() > 1, "fixture must reach channel followups");

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::services::discord::formatting::delivery::send_long_message_ctx(ctx, &content),
    )
    .await;
    gateway_server.abort();
    result
        .expect("command chunks finish")
        .expect("command chunks delivered");

    let calls = api.take();
    assert_eq!(
        calls.len(),
        chunks.len(),
        "every chunk reaches HTTP: {calls:?}"
    );
    let prefix = format!(
        "POST /api/v10/channels/{}/messages ",
        message.channel_id.get()
    );
    for (call, chunk) in calls.iter().zip(chunks) {
        let body: serde_json::Value =
            serde_json::from_str(call.strip_prefix(&prefix).expect("actual channel POST")).unwrap();
        assert_eq!(body["content"], chunk);
        assert!(body["content"].as_str().unwrap().contains("<@1234>"));
        assert_eq!(
            body["allowed_mentions"]["parse"],
            serde_json::json!(["users"])
        );
    }
}

/// #6210: the real idle JSONL relay loop over one captured supervisor StreamRelay, whose
/// sink commits each frame the way the Discord sink does, so sends are counted exactly.
pub(in crate::services::discord) mod idle_relay_harness {
    use super::super::{DC1_TICKS, ScannerTicks, next_scanner_tick, observe_scanner_ticks};
    use super::{
        IDLE_JSONL_RELAY_POLL_INTERVAL, SessionBoundDiscordRelaySink,
        supervision::run_idle_jsonl_relay_loop_with_clock,
    };
    use crate::services::cluster::stream_relay::{
        RelaySink, RelaySinkError, RelaySinkOutcome, StreamFrame, StreamRelayHandle,
    };
    use crate::services::discord::SharedData;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use serenity::model::id::ChannelId;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::time::Instant;

    struct CommittingCapture {
        frames: tokio::sync::mpsc::UnboundedSender<StreamFrame>,
        shared: Arc<SharedData>,
        channel: ChannelId,
    }

    #[async_trait::async_trait]
    impl RelaySink for CommittingCapture {
        async fn deliver(&self, frame: &StreamFrame) -> Result<RelaySinkOutcome, RelaySinkError> {
            if let Some((_, end)) = frame.relay_range {
                let coord = self.shared.tmux_relay_coord(self.channel);
                coord.confirmed_end_offset.fetch_max(end, Ordering::SeqCst);
            }
            self.frames.send(frame.clone()).expect("capture frame");
            Ok(RelaySinkOutcome::FrameAccepted)
        }
    }

    pub(in crate::services::discord) const PAYLOAD: &str = "{\"type\":\"system\",\"subtype\":\"init\"}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"회수할 응답\"}]}}\n";

    /// A registered, heartbeating tmux watcher handle for `session`.
    pub(in crate::services::discord) fn live_watcher(
        session: &str,
        output_path: &str,
    ) -> crate::services::discord::TmuxWatcherHandle {
        crate::services::discord::TmuxWatcherHandle {
            tmux_session_name: session.to_string(),
            output_path: output_path.to_string(),
            paused: Arc::default(),
            resume_offset: Arc::default(),
            cancel: Arc::default(),
            pause_epoch: Arc::default(),
            turn_delivered: Arc::default(),
            last_heartbeat_ts_ms: Arc::new(std::sync::atomic::AtomicI64::new(
                crate::services::discord::tmux_watcher_now_ms(),
            )),
        }
    }

    pub(in crate::services::discord) struct IdleRelayHarness {
        pub(in crate::services::discord) shared: Arc<SharedData>,
        pub(in crate::services::discord) transcript: std::path::PathBuf,
        session: String,
        frames: tokio::sync::mpsc::UnboundedReceiver<StreamFrame>,
        shutdown: Arc<AtomicBool>,
        task: tokio::task::JoinHandle<()>,
        _relay: StreamRelayHandle,
        scanner_ticks: ScannerTicks,
    }

    impl IdleRelayHarness {
        /// Starts on an empty transcript under `root`, so the loop's cursor begins at 0.
        pub(in crate::services::discord) async fn start(
            root: &std::path::Path,
            channel_id: u64,
            session: &str,
        ) -> Self {
            let provider = crate::services::provider::ProviderKind::Claude;
            let transcript = root.join(format!("{session}.jsonl"));
            std::fs::write(&transcript, b"").expect("empty transcript");
            let binding = crate::services::cluster::session_matcher::MatchedChannel {
                channel_id: channel_id.to_string(),
                agent_id: "agent-6210".to_string(),
                provider: provider.clone(),
                expected_session_name: session.to_string(),
                expected_rollout_path: transcript.to_str().expect("utf8 path").to_string(),
            };
            let shared = crate::services::discord::make_shared_data_for_tests();
            let (tx, frames) = tokio::sync::mpsc::unbounded_channel();
            let relay = crate::services::cluster::stream_relay::spawn_stream_relay(
                binding.clone(),
                Arc::new(CommittingCapture {
                    frames: tx,
                    shared: shared.clone(),
                    channel: ChannelId::new(channel_id),
                }),
            );
            crate::services::cluster::relay_producer_registry::global_relay_producer_registry()
                .register(session.to_string(), relay.producer());
            crate::services::cluster::session_registry::global_session_registry()
                .upsert(binding, None);
            let health = Arc::new(crate::services::discord::health::HealthRegistry::new());
            health
                .register(provider.as_str().to_string(), shared.clone())
                .await;
            let sink = Arc::new(SessionBoundDiscordRelaySink::new(health));
            let shutdown = Arc::new(AtomicBool::new(false));
            let scanner_ticks = observe_scanner_ticks();
            // Persisted row timestamps use Unix seconds. Advance the scanner's wall clock
            // at the same rate as Tokio's monotonic clock.
            let wall_start = chrono::Utc::now().timestamp();
            let clock_start = Instant::now();
            let task = tokio::spawn(run_idle_jsonl_relay_loop_with_clock(
                shutdown.clone(),
                sink,
                move || wall_start + clock_start.elapsed().as_secs() as i64,
            ));
            let mut harness = Self {
                shared,
                transcript,
                session: session.to_string(),
                frames,
                shutdown,
                task,
                _relay: relay,
                scanner_ticks,
            };
            harness.wait_for_scan().await;
            harness
        }

        async fn wait_for_scan(&mut self) -> (u64, u8) {
            next_scanner_tick(&mut self.scanner_ticks).await[&self.session]
        }

        pub(in crate::services::discord) async fn scan_without_enqueue(
            &mut self,
            elapsed: Duration,
        ) {
            tokio::time::advance(elapsed + IDLE_JSONL_RELAY_POLL_INTERVAL).await;
            let (_, pending) = self.wait_for_scan().await;
            // The scanner can enqueue a frame before the relay task records it.
            assert_ne!(pending, 2, "the scanner enqueued an unconfirmed frame");
        }

        pub(in crate::services::discord) async fn reclaimed_frames(
            &mut self,
            age: Duration,
        ) -> Vec<StreamFrame> {
            tokio::time::advance(age + IDLE_JSONL_RELAY_POLL_INTERVAL).await;
            let (_, pending) = self.wait_for_scan().await;
            assert_eq!(pending, 2, "the scanner enqueued the reclaimed frame");
            let first = await_within(self.frames.recv(), WAIT_CAP)
                .await
                .expect("reclaimed frame");
            self.scan_without_enqueue(Duration::ZERO).await;
            let mut frames = vec![first];
            frames.extend(self.sent());
            frames
        }

        /// Frames the supervisor relay handed to its sink since the last call.
        pub(in crate::services::discord) fn sent(&mut self) -> Vec<StreamFrame> {
            std::iter::from_fn(|| self.frames.try_recv().ok()).collect()
        }

        pub(in crate::services::discord) async fn stop(self) {
            self.shutdown.store(true, Ordering::Release);
            await_within(self.task, WAIT_CAP)
                .await
                .expect("idle scanner task");
            DC1_TICKS.set(None);
            crate::services::cluster::session_registry::global_session_registry()
                .remove(&self.session);
            crate::services::cluster::relay_producer_registry::global_relay_producer_registry()
                .deregister(&self.session);
        }
    }
}
