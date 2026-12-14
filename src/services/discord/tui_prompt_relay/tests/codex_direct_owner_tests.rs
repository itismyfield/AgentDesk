//! TUI-direct claims while the live tmux watcher tails a file other than the row's output.
//! A Codex TUI watcher reads the relay jsonl, never the rollout the synthetic row names.
use super::super::codex_idle_rollout::PollNote;
use super::*;
use crate::services::discord::inflight;
use crate::services::discord::session_relay_sink::tests::idle_relay_harness::live_watcher;
use crate::services::session_host;
use std::sync::atomic::AtomicU64;

const PROMPT: &str = "codex direct prompt 5704";
const RESPONSE: &str = "DIRECT_5704_OK";

fn enable_session_bound_delivery() {
    let health = Arc::new(crate::services::discord::health::HealthRegistry::new());
    crate::services::discord::session_relay_sink::SessionBoundDiscordRelaySink::new(health)
        .enable_delivery_for_test();
}

/// `(method, path, body)` of every Discord REST request the mock accepted; a rejected one is not
/// recorded, so it never counts as delivered.
type Requests = Arc<std::sync::Mutex<Vec<(String, String, String)>>>;

async fn recording_discord(channel: u64) -> (Requests, Arc<serenity::Http>, AbortOnDrop) {
    use axum::body::Bytes;
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    let requests = Requests::default();
    let next = Arc::new(AtomicU64::new(5_704_900_000));
    let recorded = requests.clone();
    let app = axum::Router::new().fallback(axum::routing::any(
        move |method: Method, uri: Uri, body: Bytes| {
            let (recorded, next) = (recorded.clone(), next.clone());
            async move {
                let path = uri.path().to_string();
                let body = String::from_utf8_lossy(&body).into_owned();
                recorded
                    .lock()
                    .unwrap()
                    .push((method.to_string(), path.clone(), body));
                if method == Method::DELETE || method == Method::PUT || path.ends_with("/typing") {
                    return StatusCode::NO_CONTENT.into_response();
                }
                let id = path
                    .rsplit('/')
                    .next()
                    .and_then(|tail| tail.parse::<u64>().ok())
                    .filter(|_| method != Method::POST)
                    .unwrap_or_else(|| next.fetch_add(1, Ordering::SeqCst));
                axum::Json(serde_json::json!({
                    "id": id.to_string(), "channel_id": channel.to_string(), "content": "",
                    "author": {"id": "1", "username": "bot", "discriminator": "0001", "avatar": null},
                    "timestamp": "2026-10-07T00:00:00+00:00", "edited_timestamp": null,
                    "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
                    "attachments": [], "embeds": [], "pinned": false, "type": 0
                }))
                .into_response()
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = serenity::HttpBuilder::new("test-token")
        .proxy(format!("http://{}", listener.local_addr().unwrap()))
        .ratelimiter_disabled(true)
        .build();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (requests, Arc::new(http), AbortOnDrop(server.abort_handle()))
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn rollout_line(value: serde_json::Value) -> String {
    format!("{value}\n")
}

fn user_line_for(text: &str) -> String {
    rollout_line(serde_json::json!({"type": "response_item", "payload": {
        "type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}}))
}

pub(super) fn opening(turn: &str, text: &str) -> String {
    rollout_line(serde_json::json!({"type": "event_msg", "payload": {
        "type": "task_started", "turn_id": turn}}))
        + &rollout_line(serde_json::json!({"type": "turn_context", "payload": {"turn_id": turn}}))
        + &user_line_for(text)
}

pub(super) fn answer_for(turn: &str, text: &str) -> String {
    rollout_line(serde_json::json!({"type": "response_item", "payload": {
        "type": "message", "id": format!("msg_{turn}"), "role": "assistant",
        "content": [{"type": "output_text", "text": text}]}}))
        + &rollout_line(serde_json::json!({"type": "event_msg", "payload": {
            "type": "task_complete", "turn_id": turn, "last_agent_message": text}}))
}

fn append(path: &Path, text: &str) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open rollout");
    file.write_all(text.as_bytes()).expect("append rollout");
}

/// One Codex TUI channel as production leaves it after a Discord turn: the binding names
/// the rollout, the live watcher tails the relay jsonl, and a supervisor producer is live.
struct CodexChannel {
    channel: ChannelId,
    tmux: String,
    rollout: PathBuf,
}

impl CodexChannel {
    fn new(shared: &Arc<SharedData>, root: &Path, channel: u64, tmux: &str) -> Self {
        Self::with_history(shared, root, channel, tmux, "")
    }

    /// `history` is rollout content the binding cursor has already passed.
    fn with_history(
        shared: &Arc<SharedData>,
        root: &Path,
        channel: u64,
        tmux: &str,
        history: &str,
    ) -> Self {
        let rollout = root.join(format!("{tmux}-rollout.jsonl"));
        let header =
            rollout_line(serde_json::json!({"type": "session_meta", "payload": {"id": "s-5704"}}))
                + history;
        std::fs::write(&rollout, &header).expect("rollout");
        let relay = session_host::session_temp_path(tmux, "jsonl");
        let generation = session_host::session_temp_path(tmux, "generation");
        std::fs::write(generation, b"1").expect("tmux generation");
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            tmux,
            crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::CodexTui,
                output_path: rollout.to_str().unwrap().to_string(),
                relay_output_path: Some(relay.clone()),
                input_fifo_path: None,
                session_id: Some("s-5704".to_string()),
                last_offset: header.len() as u64,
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
        Self {
            channel,
            tmux: tmux.to_string(),
            rollout,
        }
    }

    /// The lease the observer records for this prompt (owner resolved from the watcher).
    fn lease(&self, shared: &Arc<SharedData>) -> ExternalInputRelayLease {
        super::super::relay_ownership::record_external_turn_lease_for_output(
            shared,
            &ProviderKind::Codex,
            self.channel,
            &self.tmux,
            RuntimeHandoffKind::CodexTui,
            &self.rollout,
            chrono::Utc::now(),
        )
    }

    async fn claim(
        &self,
        shared: &Arc<SharedData>,
        anchor: u64,
        lease: &ExternalInputRelayLease,
    ) -> synthetic_start::TuiDirectSyntheticTurnClaim {
        synthetic_start::claim_tui_direct_synthetic_turn(
            shared,
            &ProviderKind::Codex,
            self.channel,
            &self.tmux,
            PROMPT,
            MessageId::new(anchor),
            lease,
        )
        .await
    }

    fn row(&self) -> Option<inflight::InflightTurnState> {
        inflight::load_inflight_state(&ProviderKind::Codex, self.channel.get())
    }
}

/// `(method, path, body)` of the Discord requests on `channel` whose body carries the answer.
fn deliveries(requests: &Requests, channel: ChannelId) -> Vec<(String, String, String)> {
    let needle = format!("/channels/{}/", channel.get());
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, path, body)| path.contains(&needle) && body.contains(RESPONSE))
        .cloned()
        .collect()
}

fn poll_notes(tmux: &str, note: PollNote) -> usize {
    let notes = super::super::codex_idle_rollout::POLL_NOTES.lock().unwrap();
    notes.get(&(tmux.to_string(), note)).copied().unwrap_or(0)
}

async fn wait_for(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    done()
}

pub(super) fn run(
    scenario: impl FnOnce(PathBuf) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>,
) {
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

pub(super) fn turn(n: u32) -> String {
    format!("019a5704-{n:04}-7000-8000-000000005704")
}

#[test]
fn codex_direct_prompt_without_terminal_consumer_keeps_only_its_notice() {
    use crate::services::discord::{
        mailbox_snapshot, mailbox_try_start_turn, tui_direct_pending_start,
    };
    use crate::services::tui_prompt_dedupe as dedupe;

    run(|root| {
        Box::pin(async move {
            dedupe::reset_state_for_tests();
            enable_session_bound_delivery();
            let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
            let mut shared =
                crate::services::discord::make_shared_data_for_tests_with_storage(None);
            let runtime = Arc::get_mut(&mut shared).unwrap();
            runtime.provider = ProviderKind::Codex;
            runtime.health_registry = (&registry).into();
            let codex =
                CodexChannel::new(&shared, &root, 5_704_980, "AgentDesk-codex-5704-unowned");
            {
                let mut settings = shared.settings.write().await;
                settings.provider = ProviderKind::Codex;
                settings.allowed_channel_ids = vec![codex.channel.get()];
            }
            registry.register("codex".into(), shared.clone()).await;
            let (requests, http, _server) = recording_discord(codex.channel.get()).await;
            let _rest = crate::services::discord::shared_state::test_rest::install(http);
            assert!(!crate::services::tui_o::turn_mode::transcript_turns(
                codex.channel.get()
            ));

            let native_turn = turn(4);
            append(&codex.rollout, &opening(&native_turn, PROMPT));
            let lease = codex.lease(&shared);
            assert_eq!(lease.relay_owner, ExternalInputRelayOwner::BridgeAdapter);
            let claim = codex.claim(&shared, 5_704_981, &lease).await;
            assert_eq!(claim.relay_owner, ExternalInputRelayOwner::BridgeAdapter);
            assert!(!claim.claimed);
            assert!(codex.row().is_none());

            let prompt = ObservedTuiPrompt {
                provider: "codex".into(),
                tmux_session_name: codex.tmux.clone(),
                prompt: PROMPT.into(),
                source_event_id: None,
                observed_at: chrono::Utc::now(),
                external_input_lease_generation: lease.generation,
                ssh_direct_observation_generation:
                    dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
                hook_prompt_id: None,
                row_prompt_id: None,
                native_turn_id: Some(native_turn),
                steer_echo: false,
                hosted_source: None,
            };
            tokio::time::timeout(
                Duration::from_secs(5),
                super::super::relay_observed_prompt(&shared, prompt),
            )
            .await
            .unwrap();

            let route = format!("/channels/{}/", codex.channel.get());
            let writes: Vec<_> = requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(method, path, _)| method != "GET" && path.contains(&route))
                .cloned()
                .collect();
            let [(method, path, body)] = writes.as_slice() else {
                panic!("{writes:?}")
            };
            assert_eq!(method, "POST");
            assert!(path.ends_with("/messages"));
            assert!(body.contains(PROMPT));
            assert!(
                dedupe::prompt_anchor_for_response("codex", &codex.tmux, codex.channel.get())
                    .is_none()
            );
            assert!(
                dedupe::external_input_relay_lease("codex", &codex.tmux, codex.channel.get())
                    .is_none()
            );
            assert!(
                tui_direct_pending_start::load_all()
                    .into_iter()
                    .all(|record| record.channel_id != codex.channel.get())
            );
            assert!(
                inflight::load_inflight_state_read_only(&ProviderKind::Codex, codex.channel.get())
                    .is_none()
            );
            assert!(
                mailbox_snapshot(&shared, codex.channel)
                    .await
                    .active_user_message_id
                    .is_none()
            );
            let next = MessageId::new(1_570_400_000_000_982);
            assert!(
                mailbox_try_start_turn(
                    &shared,
                    codex.channel,
                    Arc::new(CancelToken::new()),
                    serenity::UserId::new(42),
                    next,
                )
                .await
            );
            assert_eq!(
                mailbox_snapshot(&shared, codex.channel)
                    .await
                    .active_user_message_id,
                Some(next)
            );
            crate::services::tmux_diagnostics::set_pane_liveness_override_for_tests(
                &codex.tmux,
                None,
            );
            dedupe::clear_tmux_runtime_binding(&codex.tmux);
        })
    });
}

#[test]
fn codex_idle_scan_does_not_start_a_legacy_body_tail() {
    use crate::services::discord::outbound::o_writer_io::{ChannelLeases, GatewayPort};
    use crate::services::tui_o::{
        shadow::{CapturedRecord, ShadowProvider},
        writer::{
            deliver::{ChannelWriter, Step},
            pieces::UnitDeriver,
            test_support::Harness,
        },
    };
    use crate::services::tui_prompt_dedupe as dedupe;

    run(|root| {
        Box::pin(async move {
            dedupe::reset_state_for_tests();
            enable_session_bound_delivery();
            let shared = crate::services::discord::make_shared_data_for_tests();
            let codex = CodexChannel::new(&shared, &root, 5_704_950, "AgentDesk-codex-5704-idle");
            let (requests, http, _server) = recording_discord(codex.channel.get()).await;
            let _rest = crate::services::discord::shared_state::test_rest::install(http.clone());
            let mut observed = dedupe::subscribe_observed_prompts();
            let mut observe = async |prompt: &str, turn: &str| {
                loop {
                    let event = tokio::time::timeout(Duration::from_secs(5), observed.recv())
                        .await
                        .expect("idle scan publishes the source prompt")
                        .expect("observation channel open");
                    if event.tmux_session_name == codex.tmux {
                        assert_eq!(event.prompt, prompt);
                        assert_eq!(event.native_turn_id.as_deref(), Some(turn));
                        break;
                    }
                }
            };
            let visits = || poll_notes(&codex.tmux, PollNote::Visit);
            let (first, next) = (turn(1), turn(2));
            let capture = opening(&first, PROMPT) + &answer_for(&first, RESPONSE);
            let mut start = std::fs::metadata(&codex.rollout).unwrap().len();
            append(&codex.rollout, &capture);
            assert!(
                codex.row().is_none(),
                "ordinary idle scan has no row to recover"
            );
            super::super::CODEX_IDLE_ROLLOUT_RELAY_STARTED.store(false, Ordering::Release);
            super::super::spawn_codex_idle_rollout_relay(shared.clone());
            observe(PROMPT, &first).await;
            let visited = visits();
            assert!(wait_for(Duration::from_secs(10), || visits() >= visited + 2).await);
            assert!(codex.row().is_none());
            assert!(
                dr::read_record(&ProviderKind::Codex, codex.channel.get())
                    .is_none_or(|record| record.delivered_frontier.is_none()
                        && record.confirmed_deliveries.is_empty())
            );

            let followup = "codex idle scan follow-up";
            append(&codex.rollout, &opening(&next, followup));
            let prompt_end = std::fs::metadata(&codex.rollout).unwrap().len();
            observe(followup, &next).await;
            assert!(
                wait_for(Duration::from_secs(5), || {
                    dedupe::runtime_binding_for_tmux_session(&codex.tmux)
                        .is_some_and(|binding| binding.last_offset == prompt_end)
                })
                .await
            );
            assert!(
                deliveries(&requests, codex.channel).is_empty(),
                "no legacy body POST or edit"
            );

            let fixture = Harness::build_channel(codex.channel.get(), |_| Vec::new());
            fixture.gate.acquired();
            let mut writer = ChannelWriter::new(
                fixture.channel(),
                fixture.gate.clone(),
                Arc::new(GatewayPort::new(http, 1)),
                ChannelLeases::from_shared(shared.clone()),
                fixture.alarms.clone(),
            );
            let mut deriver = UnitDeriver::new(codex.channel.get(), ShadowProvider::Codex);
            for line in capture.lines() {
                let end = start + line.len() as u64 + 1;
                let record = CapturedRecord {
                    start,
                    end,
                    line: line.as_bytes().to_vec(),
                };
                for item in deriver.derive(&record) {
                    assert_eq!(writer.deliver(&item).await, Step::Done);
                }
                start = end;
            }
            let body = deliveries(&requests, codex.channel);
            assert_eq!(body.len(), 1, "one O body reaches Discord: {body:?}");
            assert_eq!(body[0].0, "POST");
            crate::services::tmux_diagnostics::set_pane_liveness_override_for_tests(
                &codex.tmux,
                None,
            );
            dedupe::clear_tmux_runtime_binding(&codex.tmux);
        })
    });
}

#[test]
fn codex_idle_scan_leaves_ownerless_and_rebinding_claims_untouched() {
    run(|root| Box::pin(check_claims_unchanged(root)));
}

async fn check_claims_unchanged(root: PathBuf) {
    crate::services::tui_prompt_dedupe::reset_state_for_tests();
    enable_session_bound_delivery();
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let shared = crate::services::discord::make_shared_data_for_tests();
    let rebinding = CodexChannel::new(&shared, &root, 5_704_300, "AgentDesk-codex-5704-rebind");
    let (first, next, later) = (turn(1), turn(2), turn(3));
    let earlier_turn = opening(&first, PROMPT) + &answer_for(&first, "previous answer");
    let repeat = CodexChannel::with_history(
        &shared,
        &root,
        5_704_600,
        "AgentDesk-codex-5704-repeat",
        &earlier_turn,
    );
    let (requests, http, _server) = recording_discord(repeat.channel.get()).await;
    let _rest = crate::services::discord::shared_state::test_rest::install(http);
    append(&repeat.rollout, &opening(&next, PROMPT));
    let cursor = std::fs::metadata(&repeat.rollout).unwrap().len();
    append(
        &repeat.rollout,
        &(answer_for(&next, RESPONSE) + &opening(&later, PROMPT)),
    );
    let mut lease = repeat.lease(&shared);
    lease.relay_owner = ExternalInputRelayOwner::BridgeAdapter;
    let lease = crate::services::tui_prompt_dedupe::record_external_input_turn_lease(
        "codex",
        &repeat.tmux,
        lease,
    );
    let mut legacy_row = build_tui_direct_synthetic_inflight_state(
        ProviderKind::Codex,
        repeat.channel,
        MessageId::new(5_704_601),
        None,
        PROMPT,
        &repeat.tmux,
        Some(&repeat.rollout),
        cursor,
        &lease,
        RelayOwnerKind::None,
    );
    legacy_row.native_turn_id = Some(next.clone());
    synthetic_start::tests::restore_legacy_claim(&shared, legacy_row).await;
    let row_before = repeat.row().expect("claim");
    assert_eq!(row_before.turn_start_offset, Some(cursor));
    assert_eq!(row_before.native_turn_id.as_deref(), Some(next.as_str()));
    let live_lease = || {
        crate::services::tui_prompt_dedupe::external_input_relay_lease(
            "codex",
            &repeat.tmux,
            repeat.channel.get(),
        )
    };
    let lease_before = live_lease();
    let mut rebind_row = build_tui_direct_synthetic_inflight_state(
        ProviderKind::Codex,
        rebinding.channel,
        MessageId::new(5_704_301),
        Some(MessageId::new(5_704_302)),
        "rebound turn",
        &rebinding.tmux,
        Some(Path::new(&session_host::session_temp_path(
            &rebinding.tmux,
            "jsonl",
        ))),
        0,
        &ExternalInputRelayLease::unassigned(Some(rebinding.channel.get())),
        RelayOwnerKind::Watcher,
    );
    rebind_row.rebind_origin = true;
    rebind_row.turn_source = inflight::TurnSource::ExternalAdopted;
    rebind_row.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
    inflight::save_inflight_state(&rebind_row).expect("rebind row");
    crate::services::tui_prompt_dedupe::observe_hook_prompt_by_tmux_with_prompt_id_at(
        "codex",
        &rebinding.tmux,
        PROMPT,
        None,
        chrono::Utc::now(),
    );
    let lease = rebinding.lease(&shared);
    shared.tmux_watchers.insert(
        rebinding.channel,
        live_watcher(&rebinding.tmux, rebinding.rollout.to_str().unwrap()),
    );
    assert!(!rebinding.claim(&shared, 5_704_303, &lease).await.claimed);
    super::super::CODEX_IDLE_ROLLOUT_RELAY_STARTED.store(false, Ordering::Release);
    super::super::spawn_codex_idle_rollout_relay(shared.clone());
    let relay_tick = || super::super::codex_idle_rollout::RELAY_TICKS.load(Ordering::Acquire);
    let settled_tick = relay_tick();
    let rebind_visits = poll_notes(&rebinding.tmux, PollNote::Visit);
    assert!(
        wait_for(Duration::from_secs(10), || {
            relay_tick() > settled_tick
                && poll_notes(&rebinding.tmux, PollNote::Visit) > rebind_visits
        })
        .await,
        "the relay did not sweep again and visit the rebinding channel"
    );
    // Visit is recorded before evaluation. Wait for the sweep to finish before checking duplicates.
    let visited_tick = relay_tick();
    assert!(
        wait_for(Duration::from_secs(10), || relay_tick() > visited_tick).await,
        "the relay sweep did not finish"
    );
    assert!(deliveries(&requests, repeat.channel).is_empty());
    assert!(deliveries(&requests, rebinding.channel).is_empty());
    assert_eq!(
        serde_json::to_value(repeat.row().expect("direct claim stays")).unwrap(),
        serde_json::to_value(row_before).unwrap(),
    );
    assert_eq!(live_lease(), lease_before);
    let rebind_after = rebinding.row().expect("rebind row stays");
    assert!(rebind_after.rebind_origin);
    assert_eq!(rebind_after.user_msg_id, 5_704_301);
    for codex in [&rebinding, &repeat] {
        crate::services::tmux_diagnostics::set_pane_liveness_override_for_tests(&codex.tmux, None);
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&codex.tmux);
    }
}
