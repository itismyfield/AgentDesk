//! TUI-direct claims while the live tmux watcher tails a file other than the row's output.
//! A Codex TUI watcher reads the relay jsonl, never the rollout the synthetic row names.
use super::super::codex_idle_rollout::PollNote;
use super::*;
use crate::services::cluster::stream_relay::{
    RelaySink, RelaySinkError, RelaySinkOutcome, StreamFrame,
};
use crate::services::discord::inflight;
use crate::services::discord::session_relay_sink::tests::idle_relay_harness::live_watcher;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use tokio::sync::Notify;

const PROMPT: &str = "codex direct prompt 5704";
const RESPONSE: &str = "DIRECT_5704_OK";
const OLD_RESPONSE: &str = "OLD_5704";

fn enable_session_bound_delivery() {
    let health = Arc::new(crate::services::discord::health::HealthRegistry::new());
    crate::services::discord::session_relay_sink::SessionBoundDiscordRelaySink::new(health)
        .enable_delivery_for_test();
}

/// Session-bound sink that only counts the frames a watcher forwarded.
struct CountingSink(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl RelaySink for CountingSink {
    async fn deliver(&self, _frame: &StreamFrame) -> Result<RelaySinkOutcome, RelaySinkError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(RelaySinkOutcome::FrameAccepted)
    }
}

/// `(method, path, body)` of every Discord REST request the mock accepted; a rejected one is not
/// recorded, so it never counts as delivered.
type Requests = Arc<std::sync::Mutex<Vec<(String, String, String)>>>;

async fn recording_discord(channel: u64) -> (Requests, Arc<serenity::Http>, AbortOnDrop) {
    recording_discord_failing(channel, Arc::default()).await
}

/// [`recording_discord`] that rejects the next `failing` message POSTs with a Discord error.
async fn recording_discord_failing(
    channel: u64,
    failing: Arc<AtomicUsize>,
) -> (Requests, Arc<serenity::Http>, AbortOnDrop) {
    use axum::body::Bytes;
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    let requests = Requests::default();
    let next = Arc::new(AtomicU64::new(5_704_900_000));
    let recorded = requests.clone();
    let app = axum::Router::new().fallback(axum::routing::any(
        move |method: Method, uri: Uri, body: Bytes| {
            let (recorded, next, failing) = (recorded.clone(), next.clone(), failing.clone());
            async move {
                let path = uri.path().to_string();
                let body = String::from_utf8_lossy(&body).into_owned();
                if method == Method::POST
                    && path.ends_with("/messages")
                    && failing
                        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                        .is_ok()
                {
                    let error = serde_json::json!({"code": 50035, "message": "Invalid Form Body"});
                    return (StatusCode::BAD_REQUEST, axum::Json(error)).into_response();
                }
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

fn user_line() -> String {
    rollout_line(serde_json::json!({"type": "response_item", "payload": {
        "type": "message", "role": "user", "content": [{"type": "input_text", "text": PROMPT}]}}))
}

fn answer_lines() -> String {
    answer_lines_with(RESPONSE)
}

fn answer_lines_with(text: &str) -> String {
    rollout_line(serde_json::json!({"type": "response_item", "payload": {
        "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}}))
        + &rollout_line(serde_json::json!({"type": "event_msg", "payload": {
            "type": "task_complete", "last_agent_message": text}}))
}

async fn append_answer(requests: &Requests, codex: &CodexChannel, split_tick: bool) {
    if !split_tick {
        append(&codex.rollout, &answer_lines());
        return;
    }
    append(
        &codex.rollout,
        &(rollout_line(serde_json::json!({"type": "event_msg", "payload": {
            "type": "item_completed", "item": {"type": "UserMessage"}}}))
            + &rollout_line(serde_json::json!({"type": "response_item", "payload": {
                "type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": RESPONSE}]}}))),
    );
    assert!(
        wait_for(Duration::from_secs(20), || {
            deliveries(requests, codex.channel)
                .iter()
                .any(|(method, _, body)| {
                    method == "PATCH"
                        && serde_json::from_str::<serde_json::Value>(body).unwrap()["content"]
                            == RESPONSE
                })
        })
        .await,
        "{} split tick must observe the body PATCH before completion (tail starts: {}, body scans: {}): {:?}",
        codex.tmux,
        tail_starts(codex.channel),
        poll_notes(&codex.tmux, PollNote::BodyScan),
        requests.lock().unwrap()
    );
    append(
        &codex.rollout,
        &rollout_line(serde_json::json!({"type": "event_msg", "payload": {
        "type": "task_complete", "last_agent_message": RESPONSE}})),
    );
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
        let relay = crate::services::tmux_common::session_temp_path(tmux, "jsonl");
        let generation = crate::services::tmux_common::session_temp_path(tmux, "generation");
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

async fn assert_settled_answer(requests: &Requests, codex: &CodexChannel, anchor: u64) {
    assert!(
        wait_for(Duration::from_secs(20), || {
            let messages = format!("/channels/{}/messages", codex.channel.get());
            requests.lock().unwrap().iter().any(|(method, path, body)| {
                method == "POST"
                    && path.ends_with(&messages)
                    && serde_json::from_str::<serde_json::Value>(body).unwrap()["content"]
                        .as_str()
                        .is_some_and(|content| content.starts_with("-# ⏱️ "))
            })
        })
        .await,
        "the body must reach its terminal summary: {:?}",
        requests.lock().unwrap()
    );
    let requests = requests.lock().unwrap().clone();
    let messages = format!("/channels/{}/messages", codex.channel.get());
    let anchor = format!("{messages}/{anchor}");
    let calls: Vec<_> = requests
        .iter()
        .enumerate()
        .filter_map(|(index, (method, path, body))| {
            if !matches!(method.as_str(), "POST" | "PATCH") || !path.contains(&messages) {
                return None;
            }
            let content = serde_json::from_str::<serde_json::Value>(body).unwrap()["content"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            Some((index, method.as_str(), path.as_str(), content))
        })
        .collect();
    let bodies: Vec<_> = calls
        .iter()
        .filter(|(_, method, path, content)| {
            (*method == "PATCH" && path.ends_with(&anchor)) || content.contains(RESPONSE)
        })
        .collect();
    assert!(
        (1..=2).contains(&bodies.len()),
        "one target's streaming and terminal edits: {requests:?}"
    );
    for (_, method, path, content) in &bodies {
        assert!(
            *method == "PATCH" && path.ends_with(&anchor),
            "the claimed anchor alone is edited: {requests:?}"
        );
        assert_eq!(
            content, RESPONSE,
            "retired footer leaves an exact body: {requests:?}"
        );
    }
    let last = bodies.last().expect("final body edit");
    assert_eq!(
        last.3, RESPONSE,
        "the last body call settles the answer: {requests:?}"
    );
    let summaries: Vec<_> = calls
        .iter()
        .filter(|(_, _, _, content)| content.starts_with("-# ⏱️ "))
        .collect();
    assert_eq!(summaries.len(), 1, "one completion summary: {requests:?}");
    let summary = summaries[0];
    assert!(
        summary.1 == "POST" && summary.2.ends_with(&messages),
        "summary is its own message: {requests:?}"
    );
    assert!(
        summary.0 > last.0,
        "summary follows the final body call: {requests:?}"
    );
    crate::services::turn_summary_line::assert_completed_footer(&summary.3);
}

fn tail_starts(channel: ChannelId) -> usize {
    let starts = super::super::codex_idle_rollout::TAIL_STARTS
        .lock()
        .unwrap();
    starts.iter().filter(|id| **id == channel.get()).count()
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
    use boundary_tests::{answer_for, opening, run, turn};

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
            assert_eq!(
                tail_starts(codex.channel),
                0,
                "ordinary idle scan started a legacy body tail"
            );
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
            assert_eq!(tail_starts(codex.channel), 0);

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

/// Real idle rollout recovery with a watcher on the relay jsonl: the claimed row delivers
/// its answer once, and a rebinding channel gets no rollout-side delivery.
#[test]
fn codex_direct_answer_reaches_discord_once_beside_a_relay_jsonl_watcher() {
    let _env_lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    for split_tick in [true, false] {
        let root = tempfile::tempdir().expect("isolated root");
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let _pane = boundary_tests::live_pane_tmux(root.path());
        crate::services::tui_prompt_dedupe::reset_state_for_tests();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(codex_direct_answer_scenario(root.path(), split_tick));
    }
}

async fn codex_direct_answer_scenario(root: &Path, split_tick: bool) {
    use tokio::sync::broadcast::error::TryRecvError;

    super::super::codex_idle_rollout::TAIL_STARTS
        .lock()
        .unwrap()
        .clear();
    super::super::codex_idle_rollout::POLL_NOTES
        .lock()
        .unwrap()
        .clear();
    enable_session_bound_delivery();
    // An empty writer list keeps every channel on the Legacy relay these paths serve.
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let shared = crate::services::discord::make_shared_data_for_tests();
    let hook_first = CodexChannel::new(&shared, root, 5_704_100, "AgentDesk-codex-5704-hook");
    let rebinding = CodexChannel::new(&shared, root, 5_704_300, "AgentDesk-codex-5704-rebind");
    let claim_first = CodexChannel::new(&shared, root, 5_704_400, "AgentDesk-codex-5704-claim");
    let parked = CodexChannel::new(&shared, root, 5_704_500, "AgentDesk-codex-5704-parked");
    let earlier_turn = user_line() + &answer_lines_with(OLD_RESPONSE);
    let repeat = CodexChannel::with_history(
        &shared,
        root,
        5_704_600,
        "AgentDesk-codex-5704-repeat",
        &earlier_turn,
    );
    let channels = [&hook_first, &rebinding, &claim_first, &parked, &repeat];
    let frames = Arc::new(AtomicUsize::new(0));
    let mut relays = Vec::new();
    for codex in channels {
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
        relays.push(relay);
    }
    let mut finalized = shared.inflight_signals.subscribe();
    let (requests, http, _server) = recording_discord(hook_first.channel.get()).await;
    let _rest = crate::services::discord::shared_state::test_rest::install(http);
    super::super::CODEX_IDLE_ROLLOUT_RELAY_STARTED.store(false, Ordering::Release);
    super::super::spawn_codex_idle_rollout_relay(shared.clone());

    // Hook first: the UserPromptSubmit hook records the prompt, the rollout scan sees a
    // recent duplicate and only advances its cursor, then the observer claims.
    crate::services::tui_prompt_dedupe::observe_hook_prompt_by_tmux_with_prompt_id_at(
        "codex",
        &hook_first.tmux,
        PROMPT,
        None,
        chrono::Utc::now(),
    );
    append(&hook_first.rollout, &user_line());
    let prompt_end = std::fs::metadata(&hook_first.rollout).unwrap().len();
    assert!(
        wait_for(Duration::from_secs(5), || {
            crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&hook_first.tmux)
                .is_some_and(|binding| binding.last_offset == prompt_end)
        })
        .await,
        "the idle loop never scanned past the hook-observed prompt"
    );
    let lease = hook_first.lease(&shared);
    assert!(hook_first.claim(&shared, 5_704_101, &lease).await.claimed);
    append_answer(&requests, &hook_first, split_tick).await;
    assert!(
        wait_for(Duration::from_secs(15), || !deliveries(
            &requests,
            hook_first.channel
        )
        .is_empty())
        .await,
        "hook-first answer never reached Discord: {:?}",
        requests.lock().unwrap()
    );

    // Claim before the scan: the claim's start sits before the prompt, and the repair tail
    // must deliver under that boundary rather than restamp it.
    crate::services::tui_prompt_dedupe::observe_hook_prompt_by_tmux_with_prompt_id_at(
        "codex",
        &claim_first.tmux,
        PROMPT,
        None,
        chrono::Utc::now(),
    );
    let lease = claim_first.lease(&shared);
    let claim = claim_first.claim(&shared, 5_704_401, &lease).await;
    assert!(claim.claimed);
    append(&claim_first.rollout, &user_line());
    let prompt_end = std::fs::metadata(&claim_first.rollout).unwrap().len();
    assert!(claim.turn_start_offset < prompt_end);
    append(&claim_first.rollout, &answer_lines());
    assert!(
        wait_for(Duration::from_secs(15), || !deliveries(
            &requests,
            claim_first.channel
        )
        .is_empty())
        .await,
        "claim-first answer never reached Discord: {:?}",
        requests.lock().unwrap()
    );

    // A repair tail parked just before bridge capture: the polls meanwhile start no second tail.
    let (entered, resume) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *super::super::codex_idle_rollout::CAPTURE_PAUSE
        .lock()
        .unwrap() = Some((parked.channel.get(), entered.clone(), resume.clone()));
    crate::services::tui_prompt_dedupe::observe_hook_prompt_by_tmux_with_prompt_id_at(
        "codex",
        &parked.tmux,
        PROMPT,
        None,
        chrono::Utc::now(),
    );
    let lease = parked.lease(&shared);
    assert!(parked.claim(&shared, 5_704_501, &lease).await.claimed);
    append(&parked.rollout, &(user_line() + &answer_lines()));
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("the repair tail reaches bridge capture");
    assert_eq!(parked.row().expect("parked row").current_msg_id, 0);
    let visits = poll_notes(&parked.tmux, PollNote::Visit);
    assert!(
        wait_for(Duration::from_secs(10), || poll_notes(
            &parked.tmux,
            PollNote::Visit
        ) >= visits + 2)
        .await,
        "polls stopped visiting the parked session"
    );
    assert_eq!(
        tail_starts(parked.channel),
        1,
        "polls during the parked tail start no other"
    );
    resume.notify_one();
    assert!(
        wait_for(Duration::from_secs(15), || !deliveries(
            &requests,
            parked.channel
        )
        .is_empty())
        .await,
        "parked answer never reached Discord"
    );

    // Same prompt after a completed turn, claimed before it lands: the repair poll meets only
    // the earlier prompt and must leave the claim, its lease and the cursor as they stand.
    crate::services::tui_prompt_dedupe::observe_hook_prompt_by_tmux_with_prompt_id_at(
        "codex",
        &repeat.tmux,
        PROMPT,
        None,
        chrono::Utc::now(),
    );
    let lease = repeat.lease(&shared);
    let claim = repeat.claim(&shared, 5_704_601, &lease).await;
    assert!(claim.claimed);
    let cursor = std::fs::metadata(&repeat.rollout).unwrap().len();
    assert_eq!(claim.turn_start_offset, cursor);
    let row_before = serde_json::to_value(repeat.row().expect("repeat row")).unwrap();
    let live_lease = || {
        crate::services::tui_prompt_dedupe::external_input_relay_lease(
            "codex",
            &repeat.tmux,
            repeat.channel.get(),
        )
    };
    let lease_before = live_lease();
    assert!(
        wait_for(Duration::from_secs(10), || poll_notes(
            &repeat.tmux,
            PollNote::EarlierPrompt
        ) > 0)
        .await,
        "the repair poll never met the earlier prompt"
    );
    let visits = poll_notes(&repeat.tmux, PollNote::Visit);
    assert!(
        wait_for(Duration::from_secs(10), || poll_notes(
            &repeat.tmux,
            PollNote::Visit
        ) > visits)
        .await,
        "polls stopped visiting the repeat session"
    );
    assert_eq!(
        serde_json::to_value(repeat.row().expect("repeat row")).unwrap(),
        row_before,
        "the claim stands as it was"
    );
    assert_eq!(live_lease(), lease_before);
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&repeat.tmux);
    assert_eq!(binding.expect("repeat binding").last_offset, cursor);
    assert_eq!(tail_starts(repeat.channel), 0);
    append(&repeat.rollout, &(user_line() + &answer_lines()));
    assert!(
        wait_for(Duration::from_secs(15), || !deliveries(
            &requests,
            repeat.channel
        )
        .is_empty())
        .await,
        "repeated prompt's answer never reached Discord: {:?}",
        requests.lock().unwrap()
    );

    // Rebind: a watcher-owned rebind row holds the channel while its writer feeds the relay
    // jsonl, so the direct input gets no synthetic row and the loop adds no delivery.
    let mut rebind_row = build_tui_direct_synthetic_inflight_state(
        ProviderKind::Codex,
        rebinding.channel,
        MessageId::new(5_704_301),
        Some(MessageId::new(5_704_302)),
        "rebound turn",
        &rebinding.tmux,
        Some(Path::new(&crate::services::tmux_common::session_temp_path(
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
    assert!(!rebinding.claim(&shared, 5_704_303, &lease).await.claimed);
    append(&rebinding.rollout, &(user_line() + &answer_lines()));

    let settled_channels = [
        (&hook_first, 5_704_101),
        (&claim_first, 5_704_401),
        (&parked, 5_704_501),
        (&repeat, 5_704_601),
    ];
    let mut finalized_turns = Vec::new();
    crate::test_support::wait::await_within(
        async {
            while settled_channels
                .iter()
                .any(|(codex, _)| !finalized_turns.contains(&codex.channel.get()))
            {
                let inflight::InflightSignal::Completed { channel_id, .. } =
                    finalized.recv().await.expect("completion evidence");
                finalized_turns.push(channel_id);
            }
        },
        Duration::from_secs(15),
    )
    .await;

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
    loop {
        match finalized.try_recv() {
            Ok(inflight::InflightSignal::Completed { channel_id, .. }) => {
                finalized_turns.push(channel_id);
            }
            Err(TryRecvError::Empty) => break,
            Err(error) => panic!("completion evidence was lost: {error:?}"),
        }
    }
    for (codex, anchor) in settled_channels {
        assert_settled_answer(&requests, codex, anchor).await;
        let turns = finalized_turns
            .iter()
            .filter(|id| **id == codex.channel.get());
        assert_eq!(turns.count(), 1, "one bridge turn delivers {}", codex.tmux);
        assert!(codex.row().is_none(), "{} row cleared", codex.tmux);
        let mailbox = crate::services::discord::mailbox_snapshot(&shared, codex.channel).await;
        assert_eq!(
            mailbox.active_user_message_id, None,
            "{} released",
            codex.tmux
        );
        assert_eq!(tail_starts(codex.channel), 1, "one tail for {}", codex.tmux);
    }
    assert!(deliveries(&requests, rebinding.channel).is_empty());
    assert!(
        !requests
            .lock()
            .unwrap()
            .iter()
            .any(|(_, _, body)| body.contains(OLD_RESPONSE)),
        "an earlier turn's answer is never sent"
    );
    assert_eq!(
        frames.load(Ordering::SeqCst),
        0,
        "no watcher frame reached a sink"
    );
    let rebind_after = rebinding.row().expect("rebind row stays");
    assert!(rebind_after.rebind_origin);
    assert_eq!(rebind_after.user_msg_id, 5_704_301);
    for codex in channels {
        crate::services::cluster::relay_producer_registry::global_relay_producer_registry()
            .deregister(&codex.tmux);
        crate::services::tmux_diagnostics::set_pane_liveness_override_for_tests(&codex.tmux, None);
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&codex.tmux);
    }
    drop(relays);
}

/// Codex direct input whose claim lands after the idle loop's cursor moved on.
mod boundary_tests;
