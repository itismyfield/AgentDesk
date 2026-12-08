//! Each Codex direct input's answer starts at its own prompt's end, however far the scan cursor
//! moved first. Records and hooks carry native turn ids as measured on codex-cli 0.160.1.
use super::*;
use crate::services::claude_tui::hook_server::{HookEvent, HookEventKind};
use crate::services::tui_prompt_dedupe::ObservedTuiPrompt;

const PROMPT2: &str = "codex direct prompt 5704 second";
const RESPONSE2: &str = "DIRECT_5704_SECOND";
fn user_line_for(text: &str) -> String {
    rollout_line(serde_json::json!({"type": "response_item", "payload": {
        "type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}}))
}

/// A turn's opening records through its prompt: `task_started`, `turn_context`, the prompt.
fn opening(turn: &str, text: &str) -> String {
    rollout_line(serde_json::json!({"type": "event_msg", "payload": {
        "type": "task_started", "turn_id": turn}}))
        + &rollout_line(serde_json::json!({"type": "turn_context", "payload": {"turn_id": turn}}))
        + &user_line_for(text)
}

/// The record Codex writes right after a user record; the scanner reads it as a non-prompt line.
fn item_completed_line_for(turn: &str) -> String {
    rollout_line(
        serde_json::json!({"type": "event_msg", "payload": {"type": "item_completed",
        "turn_id": turn, "item": {"type": "UserMessage"}}}),
    )
}

/// A turn's answer and its `task_complete`.
fn answer_for(turn: &str, text: &str) -> String {
    rollout_line(serde_json::json!({"type": "response_item", "payload": {
        "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}}))
        + &rollout_line(serde_json::json!({"type": "event_msg", "payload": {
            "type": "task_complete", "turn_id": turn, "last_agent_message": text}}))
}

/// Codex's Stop hook for `turn` on the live hook broadcast the rollout tail reads.
fn publish_stop(tmux: &str, turn: &str) {
    crate::services::claude_tui::hook_server::publish_hook_event_for_tests(HookEvent {
        original_context: None,
        provider: "codex".to_string(),
        session_id: tmux.to_string(),
        kind: HookEventKind::Stop,
        received_at: chrono::Utc::now(),
        payload: serde_json::json!({"hook_event_name": "Stop", "turn_id": turn}),
        fanout: None,
    });
}

/// One Codex channel under the real idle rollout loop and observer, Discord recorded.
struct Fixture {
    shared: Arc<SharedData>,
    automatic: bool,
    codex: CodexChannel,
    requests: Requests,
    frames: Arc<AtomicUsize>,
    finalized: tokio::sync::broadcast::Receiver<inflight::InflightSignal>,
    observed: tokio::sync::broadcast::Receiver<ObservedTuiPrompt>,
    hooks: tokio::sync::broadcast::Sender<HookEvent>,
    _relay: crate::services::cluster::stream_relay::StreamRelayHandle,
    _rest: crate::services::discord::shared_state::test_rest::Guard,
    _server: AbortOnDrop,
    _registry: Arc<crate::services::discord::health::HealthRegistry>,
}

impl Fixture {
    async fn start(root: &Path, channel: u64, tmux: &str) -> Self {
        Self::start_with(root, channel, tmux, false).await
    }

    /// `resume`: a restarted process — the rollout stays and the binding cursor sits at its end.
    async fn start_with(root: &Path, channel: u64, tmux: &str, resume: bool) -> Self {
        Self::start_inner(
            root,
            channel,
            tmux,
            resume,
            crate::services::discord::make_shared_data_for_tests(),
            false,
        )
        .await
    }

    async fn start_inner(
        root: &Path,
        channel: u64,
        tmux: &str,
        resume: bool,
        shared: Arc<SharedData>,
        automatic: bool,
    ) -> Self {
        let fixture = Self::prepare_inner(root, channel, tmux, resume, shared, automatic).await;
        fixture.start_idle_rollout_relay();
        fixture
    }

    async fn prepare_inner(
        root: &Path,
        channel: u64,
        tmux: &str,
        resume: bool,
        mut shared: Arc<SharedData>,
        automatic: bool,
    ) -> Self {
        enable_session_bound_delivery();
        // The channel provider owns automatic input notices.
        let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
        Arc::get_mut(&mut shared)
            .expect("fresh shared")
            .health_registry = (&registry).into();
        let codex = if resume {
            resumed_channel(&shared, root, channel, tmux)
        } else {
            CodexChannel::new(&shared, root, channel, tmux)
        };
        let frames = Arc::new(AtomicUsize::new(0));
        let relay = crate::services::cluster::stream_relay::spawn_stream_relay(
            crate::services::cluster::session_matcher::MatchedChannel {
                channel_id: codex.channel.get().to_string(),
                agent_id: "agent-5704".to_string(),
                provider: ProviderKind::Codex,
                expected_session_name: codex.tmux.clone(),
                expected_rollout_path: codex.rollout.to_str().unwrap().to_string(),
            },
            Arc::new(CountingSink(frames.clone())),
        );
        crate::services::cluster::relay_producer_registry::global_relay_producer_registry()
            .register(codex.tmux.clone(), relay.producer());
        let finalized = shared.inflight_signals.subscribe();
        let failing_posts = Arc::new(AtomicUsize::new(0));
        let (requests, http, server) =
            recording_discord_failing(codex.channel.get(), failing_posts).await;
        registry
            .set_utility_bot_http_for_tests(
                crate::domain::bot_role::UtilityBotRole::Notify,
                http.clone(),
            )
            .await;
        let rest = crate::services::discord::shared_state::test_rest::install(http);
        registry.register("codex".into(), shared.clone()).await;
        let observed = crate::services::tui_prompt_dedupe::subscribe_observed_prompts();
        // The PG entry test uses production's callback; other scenarios relay observations explicitly.
        let (hooks, hook_rx) = tokio::sync::broadcast::channel(64);
        let hook_probe = Arc::new(super::super::super::hook_observer::HookObserverProbe::default());
        let relay_shared = shared.clone();
        super::super::super::hook_observer::spawn_tui_prompt_relay_observer_inner(
            "codex".to_string(),
            hook_rx,
            move |prompt| {
                let shared = relay_shared.clone();
                Box::pin(async move {
                    if automatic {
                        super::super::super::relay_observed_prompt(&shared, prompt).await;
                    }
                })
            },
            Some(hook_probe),
        );
        Self {
            shared,
            automatic,
            codex,
            requests,
            frames,
            finalized,
            observed,
            hooks,
            _relay: relay,
            _rest: rest,
            _server: server,
            _registry: registry,
        }
    }

    fn start_idle_rollout_relay(&self) {
        super::super::super::CODEX_IDLE_ROLLOUT_RELAY_STARTED.store(false, Ordering::Release);
        super::super::super::spawn_codex_idle_rollout_relay(self.shared.clone());
    }

    /// The Codex UserPromptSubmit hook for `prompt` in native turn `turn`; a steer names the
    /// running turn.
    fn send_hook(&self, prompt: &str, turn: &str) {
        self.hooks
            .send(HookEvent {
                original_context: None,
                provider: "codex".to_string(),
                session_id: self.codex.tmux.clone(),
                kind: HookEventKind::UserPromptSubmit,
                received_at: chrono::Utc::now(),
                payload: serde_json::json!({"hook_event_name": "UserPromptSubmit",
                    "session_id": "s-5704", "turn_id": turn, "prompt": prompt}),
                fanout: None,
            })
            .expect("hook observer listening");
    }

    /// The hook and the event it publishes.
    async fn hook(&mut self, prompt: &str, turn: &str) -> ObservedTuiPrompt {
        self.send_hook(prompt, turn);
        loop {
            let event = tokio::time::timeout(Duration::from_secs(5), self.observed.recv())
                .await
                .expect("the hook publishes its observation")
                .expect("observation channel open");
            if event.tmux_session_name == self.codex.tmux && event.prompt == prompt {
                return event;
            }
        }
    }

    fn append(&self, text: &str) -> u64 {
        append(&self.codex.rollout, text);
        std::fs::metadata(&self.codex.rollout).unwrap().len()
    }

    /// Waits until the idle loop scanned through `end` and polled twice more, as the
    /// observer's announcement and placeholder take in production.
    async fn scanned_past(&self, end: u64) {
        let tmux = self.codex.tmux.clone();
        assert!(
            wait_for(Duration::from_secs(15), || {
                crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&tmux)
                    .is_some_and(|binding| binding.last_offset >= end)
            })
            .await,
            "the idle loop never scanned through {end}"
        );
        let visits = poll_notes(&tmux, PollNote::Visit);
        assert!(
            wait_for(Duration::from_secs(5), || poll_notes(
                &tmux,
                PollNote::Visit
            ) >= visits + 2)
            .await,
            "polls stopped visiting the session"
        );
    }

    /// `(method, path, body)` of Discord requests whose body carries `text`.
    fn sent(&self, text: &str) -> Vec<(String, String, String)> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, body)| body.contains(text))
            .cloned()
            .collect()
    }

    async fn delivered(&self, text: &str) -> bool {
        wait_for(Duration::from_secs(15), || !self.sent(text).is_empty()).await
    }

    /// HTTP precedes finalization; each owning bridge turn must finish before the settle drain.
    async fn wait_completed_turns(&mut self, turn_ids: &[u64]) -> usize {
        let tmux = self.codex.tmux.clone();
        let settle = async move {
            let visits = poll_notes(&tmux, PollNote::Visit);
            assert!(
                wait_for(Duration::from_secs(10), || poll_notes(
                    &tmux,
                    PollNote::Visit
                ) >= visits + 2)
                .await,
                "the idle loop stopped during the completion settle window"
            );
        };
        completion_wait_tests::wait(
            &mut self.finalized,
            self.codex.channel.get(),
            turn_ids,
            settle,
        )
        .await
    }

    /// The answer only edits `anchor` (streaming edits included) and its last edit's JSON
    /// content is exactly `text`.
    fn assert_answer(&self, text: &str, anchor: u64) {
        let sent = self.sent(text);
        let anchor = format!("/channels/{}/messages/{anchor}", self.codex.channel.get());
        assert!(
            !sent.is_empty()
                && sent
                    .iter()
                    .all(|(method, path, _)| method == "PATCH" && path.ends_with(&anchor)),
            "{sent:?}"
        );
        let body = &sent.last().unwrap().2;
        let content = serde_json::from_str::<serde_json::Value>(body).unwrap()["content"].clone();
        assert_eq!(content, text);
    }

    /// The turn ended cleanly: row, mailbox and prompt anchor released, no sink frame.
    async fn assert_released(&self) {
        assert!(self.codex.row().is_none(), "row cleared");
        let mailbox =
            crate::services::discord::mailbox_snapshot(&self.shared, self.codex.channel).await;
        assert_eq!(mailbox.active_user_message_id, None, "mailbox released");
        assert!(
            crate::services::tui_prompt_dedupe::prompt_anchor_for_response(
                "codex",
                &self.codex.tmux,
                self.codex.channel.get(),
            )
            .is_none(),
            "prompt anchor consumed"
        );
        assert_eq!(
            self.frames.load(Ordering::SeqCst),
            0,
            "no wrapper sink frame"
        );
    }

    /// The anchor `text`'s answer edits.
    fn anchor_of(&self, text: &str) -> u64 {
        let sent = self.sent(text);
        let path = &sent.last().expect("answer sent").1;
        path.rsplit('/').next().unwrap().parse().expect("anchor id")
    }

    /// Durable deferred starts on this channel: `(prompt, anchor)`.
    fn pending_starts(&self) -> Vec<(String, u64)> {
        crate::services::discord::tui_direct_pending_start::load_all()
            .into_iter()
            .filter(|record| record.channel_id == self.codex.channel.get())
            .map(|record| (record.prompt_text, record.anchor_message_id))
            .collect()
    }

    /// Each answer reached its own anchor, exactly, in input order, one turn and tail each.
    async fn assert_answers_in_order(&mut self, answers: &[&str], tails: Option<usize>) {
        for text in answers {
            assert!(
                self.delivered(text).await,
                "{text} never reached Discord: {:?}",
                self.requests.lock().unwrap()
            );
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let mut anchors = Vec::new();
        for text in answers {
            let anchor = self.anchor_of(text);
            self.assert_answer(text, anchor);
            assert!(!anchors.contains(&anchor), "{text} shares an anchor");
            anchors.push(anchor);
        }
        let first_edit = |text: &str| {
            let requests = self.requests.lock().unwrap();
            requests.iter().position(|(_, _, body)| body.contains(text))
        };
        for pair in answers.windows(2) {
            assert!(
                first_edit(pair[0]) < first_edit(pair[1]),
                "answers keep input order"
            );
        }
        assert_eq!(self.wait_completed_turns(&anchors).await, answers.len());
        if let Some(tails) = tails {
            assert_eq!(tail_starts(self.codex.channel), tails, "one tail per input");
        }
        self.assert_released().await;
    }

    fn finish(self) {
        crate::services::cluster::relay_producer_registry::global_relay_producer_registry()
            .deregister(&self.codex.tmux);
        crate::services::tmux_diagnostics::set_pane_liveness_override_for_tests(
            &self.codex.tmux,
            None,
        );
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&self.codex.tmux);
    }
}

/// A `tmux` on PATH that reports every pane live until `kill_panes`; the caller holds the
/// shared env lock.
fn live_pane_tmux(root: &Path) -> crate::config::TestEnvVarGuard {
    use std::os::unix::fs::PermissionsExt;
    let dir = root.join("fake-tmux");
    std::fs::create_dir_all(&dir).expect("fake tmux dir");
    let tmux = dir.join("tmux");
    std::fs::write(
        &tmux,
        "#!/bin/sh\nwhile [ \"${1#-}\" != \"$1\" ]; do case \"$1\" in -L|-S) shift;; esac; shift; done\ncase \"$1\" in list-sessions) /bin/cat \"$(dirname \"$0\")/names\" 2>/dev/null;; list-panes) [ -f \"$(dirname \"$0\")/dead\" ] && echo 1 || echo 0;; capture-pane) [ ! -f \"$(dirname \"$0\")/ready\" ] || echo 'Ready for input (type message + Enter)';; esac\nexit 0\n",
    )
    .expect("fake tmux");
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(&dir)
}

/// The channel a restarted process rebuilds over the rollout already on disk.
fn resumed_channel(
    shared: &Arc<SharedData>,
    root: &Path,
    channel: u64,
    tmux: &str,
) -> CodexChannel {
    let rollout = root.join(format!("{tmux}-rollout.jsonl"));
    let relay = crate::services::tmux_common::session_temp_path(tmux, "jsonl");
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
        tmux,
        crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::CodexTui,
            output_path: rollout.to_str().unwrap().to_string(),
            relay_output_path: Some(relay.clone()),
            input_fifo_path: None,
            session_id: Some("s-5704".to_string()),
            last_offset: std::fs::metadata(&rollout).unwrap().len(),
            relay_last_offset: Some(0),
        },
    );
    let channel = ChannelId::new(channel);
    shared
        .tmux_watchers
        .insert(channel, live_watcher(tmux, &relay));
    crate::services::tmux_diagnostics::set_pane_liveness_override_for_tests(
        tmux,
        Some(crate::services::platform::tmux::PaneLiveness::Live),
    );
    CodexChannel {
        channel,
        tmux: tmux.to_string(),
        rollout,
    }
}

fn run(scenario: impl FnOnce(PathBuf) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>) {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_max_level(tracing::Level::DEBUG)
        .try_init();
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::tempdir().expect("isolated root");
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(scenario(root.path().to_path_buf()));
}

/// A Codex native turn id shaped like the measured ones; `n` tells turns apart.
fn turn(n: u32) -> String {
    format!("019a5704-{n:04}-7000-8000-000000005704")
}

/// A Discord-origin prompt lands and is scanned while a direct input waits for its claim.
#[test]
fn codex_direct_answer_keeps_its_boundary_when_a_discord_prompt_lands_first() {
    run(|root| {
        Box::pin(async move {
            let mut fx = Fixture::start(&root, 5_704_920, "AgentDesk-codex-5704-discord").await;
            let (t1, t2) = (turn(1), turn(2));
            let first = fx.hook(PROMPT, &t1).await;
            fx.append(
                &(opening(&t1, PROMPT)
                    + &item_completed_line_for(&t1)
                    + &answer_for(&t1, RESPONSE)),
            );
            crate::services::tui_prompt_dedupe::record_suppressed_discord_origin_prompt(
                "codex",
                &fx.codex.tmux,
                PROMPT2,
            );
            let discord_end = fx.append(&opening(&t2, PROMPT2));
            fx.append(&item_completed_line_for(&t2));
            fx.scanned_past(discord_end).await;
            super::super::super::relay_observed_prompt(&fx.shared, first).await;
            let anchor = fx.codex.row().expect("direct claim").user_msg_id;
            assert!(
                fx.delivered(RESPONSE).await,
                "answer never reached Discord: {:?}",
                fx.requests.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_secs(2)).await;
            fx.assert_answer(RESPONSE, anchor);
            assert_eq!(fx.wait_completed_turns(&[anchor]).await, 1);
            assert_eq!(
                tail_starts(fx.codex.channel),
                1,
                "no tail for the Discord prompt"
            );
            fx.assert_released().await;
            fx.finish();
        })
    });
}

/// The same prompt typed twice, more than the dedupe window apart: each answer stays on
/// the input whose record it follows.
#[test]
fn codex_direct_same_prompt_twice_keeps_each_answer_on_its_own_input() {
    run(|root| {
        Box::pin(async move {
            let mut fx = Fixture::start(&root, 5_704_940, "AgentDesk-codex-5704-same").await;
            let (t1, t2) = (turn(1), turn(2));
            let first = fx.hook(PROMPT, &t1).await;
            fx.append(&opening(&t1, PROMPT));
            let first_turn_end =
                fx.append(&(item_completed_line_for(&t1) + &answer_for(&t1, RESPONSE)));
            fx.scanned_past(first_turn_end).await;
            crate::services::tui_prompt_dedupe::age_observed_prompt_records_for_tests(
                "codex",
                &fx.codex.tmux,
                Duration::from_secs(31),
            );
            let second = fx.hook(PROMPT, &t2).await;
            let second_end = fx.append(&opening(&t2, PROMPT));
            fx.append(&(item_completed_line_for(&t2) + &answer_for(&t2, RESPONSE2)));
            fx.scanned_past(second_end).await;
            super::super::super::relay_observed_prompt(&fx.shared, first).await;
            let first_anchor = fx.codex.row().expect("first claim").user_msg_id;
            super::super::super::relay_observed_prompt(&fx.shared, second).await;
            let second_anchor = fx.pending_starts()[0].1;
            fx.assert_answers_in_order(&[RESPONSE, RESPONSE2], Some(2))
                .await;
            assert_eq!(fx.anchor_of(RESPONSE), first_anchor);
            assert_eq!(fx.anchor_of(RESPONSE2), second_anchor);
            fx.finish();
        })
    });
}

#[test]
fn codex_idle_pinned_terminal_skips_legacy_body_and_drains() {
    run(|root| {
        Box::pin(async move {
            use crate::services::agent_protocol::{CapturedTuiTerminalSource, NativeTerminalKind};
            use crate::services::discord::{
                make_shared_data_for_tests_with_storage, tui_prompt_relay,
            };
            use std::os::unix::fs::MetadataExt;

            let _boot_workers =
                crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                    crate::services::tui_o::cutover::test_override::CHANNELS_ENV,
                    std::ffi::OsStr::new("[]"),
                );
            let _pane = live_pane_tmux(&root);
            std::fs::write(root.join("fake-tmux/ready"), b"").unwrap();
            let root = root.canonicalize().unwrap();
            let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
            Arc::get_mut(&mut shared)
                .unwrap()
                .router_ports
                .capture_dormant_partial = |shared, row, output| {
                Box::pin(tui_prompt_relay::capture_dormant_partial(
                    shared, row, output,
                ))
            };
            let (channel, tmux) = (5_704_965, "AgentDesk-codex-5704-pinned");
            let (a, b) = (turn(1), turn(2));
            let path = root.join(format!("{tmux}-rollout.jsonl"));
            std::fs::write(
                &path,
                rollout_line(serde_json::json!({"type":"session_meta", "payload":{"id":"s-5704"}}))
                    + &opening(&a, PROMPT),
            )
            .unwrap();
            std::fs::write(
                crate::services::tmux_common::session_temp_path(tmux, "generation"),
                b"1",
            )
            .unwrap();
            let mut fx = Fixture::prepare_inner(&root, channel, tmux, true, shared, false).await;
            crate::services::cluster::relay_producer_registry::global_relay_producer_registry()
                .deregister(tmux);
            let prompt = fx.hook(PROMPT, &a).await;
            tui_prompt_relay::relay_observed_prompt(&fx.shared, prompt).await;
            let provider = ProviderKind::Codex;
            let lease = crate::services::tui_prompt_dedupe::external_input_relay_lease(
                "codex", tmux, channel,
            )
            .unwrap();
            let bridge = synthetic_start::bridge_handoff::capture(
                &fx.shared,
                &provider,
                fx.codex.channel,
                tmux,
                &path,
                &lease,
            )
            .await
            .unwrap();
            let mut row = bridge.row.clone();
            let mut baseline = row.clone();
            let identity = inflight::InflightTurnIdentity::from_state(&row);
            let end = fx.append(&answer_for(&a, RESPONSE));
            let source = std::fs::metadata(&path).unwrap();
            let frame = StreamMessage::CodexTuiTerminalDone {
                result: RESPONSE.into(),
                session_id: Some("s-5704".into()),
                rollout_path: path.display().to_string(),
                tmux_session_name: tmux.into(),
                turn_nonce: row.turn_nonce.clone().unwrap(),
                source_start: row.turn_start_offset.unwrap(),
                complete_record_end: end,
                kind: NativeTerminalKind::Completed,
                captured_source: Some(CapturedTuiTerminalSource {
                    generation_mtime_ns:
                        crate::services::discord::turn_bridge::tmux_generation_file_mtime_ns(tmux),
                    source_file_dev: source.dev(),
                    source_file_ino: source.ino(),
                    actor: Arc::downgrade(&bridge.actor),
                }),
            };
            let (_, admitted, _, _) = row
                .admit_tui_terminal_frame(
                    &mut baseline,
                    &identity,
                    true,
                    (&fx.shared, &bridge.actor),
                    RESPONSE,
                    frame,
                )
                .await
                .unwrap();
            assert!(admitted.is_some() && row.requires_pinned_terminal_recovery());
            drop(bridge);
            let successor = fx.hook(PROMPT2, &b).await;
            fx.append(&opening(&b, PROMPT2));
            assert!(
                inflight::CodexRange::from_retained_tui_terminal(&row)
                    .unwrap()
                    .revalidated_source(&row)
                    .unwrap()
                    .is_some()
            );
            fx.start_idle_rollout_relay();
            assert!(
                wait_for(Duration::from_secs(10), || poll_notes(
                    tmux,
                    PollNote::Visit
                ) >= 2)
                .await
            );
            assert!(
                fx.sent(RESPONSE)
                    .into_iter()
                    .all(|(method, _, _)| method != "POST" && method != "PATCH"),
                "the idle poll reposted the pinned terminal body"
            );
            let receipt: Vec<String> = sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id = $1 AND terminal_outcome IS NOT NULL")
                .bind(crate::db::turns::discord_turn_id(channel, row.user_msg_id))
                .fetch_all(&pool).await.unwrap();
            assert_eq!(receipt, ["completed"]);
            assert!(fx.codex.row().is_none(), "pinned terminal retired");

            tui_prompt_relay::relay_observed_prompt(&fx.shared, successor).await;
            let next = fx.codex.row().expect("next input claimed").user_msg_id;
            fx.append(&answer_for(&b, RESPONSE2));
            assert!(fx.delivered(RESPONSE2).await);
            fx.assert_answer(RESPONSE2, next);
            assert_eq!(fx.wait_completed_turns(&[next]).await, 1);
            assert_eq!(tail_starts(fx.codex.channel), 1);
            fx.assert_released().await;
            fx.finish();
            pool.close().await;
            db.drop().await;
        })
    });
}

/// Completion identity and the final settle drain shared by direct-input fixtures.
mod completion_wait_tests;
/// Answers ending around a Stop hook, a queued shell turn, or a Discord turn's steer.
mod loss_tests;
