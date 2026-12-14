use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::task_notification_delivery as cards;
use crate::services::session_backend::StreamLineState;
use crate::services::session_host;
use crate::services::tui_o::{cutover, shadow::ShadowProvider};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[path = "fixtures/o_writer.rs"]
mod writer;

#[path = "o_adoption_e2e_tests.rs"]
mod adoption;

const BODY: &str = "동일한 응답 본문 — delivered by O";
const TURN_DONE: &str = "-# ✅ 완료";
const CHILD: &str = "ADK_O_DELIVERY_E2E_CHILD";

fn isolated(name: &str) -> bool {
    if std::env::var_os(CHILD).is_some() {
        crate::services::discord::health::test_support::install_runtime_ports_for_tests();
        return true;
    }
    let base = Path::new(crate::runtime_layout::REPO_ROOT).join("target/o-delivery-e2e");
    std::fs::create_dir_all(&base).unwrap();
    let root = tempfile::tempdir_in(base).unwrap();
    let qualified = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", &qualified, "--nocapture"])
        .env(CHILD, "1")
        .env("AGENTDESK_ROOT_DIR", root.path())
        .env("TMPDIR", root.path())
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "")
        .env_remove("DATABASE_URL");
    let output = child.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
    false
}

#[derive(Clone, Copy)]
enum Turn {
    Codex,
    LateCodex,
    Task,
}

fn transcript(turn: Turn) -> String {
    let assistant = serde_json::json!({"type":"assistant", "uuid":"row-answer", "apiBlockIndex":0,
        "message":{"id":"answer", "content":[{"type":"text", "text":BODY}]}});
    let mut rows = match turn {
        Turn::Codex | Turn::LateCodex => vec![
            serde_json::json!({"type":"response_item", "payload":{"type":"message", "role":"assistant", "id":"answer", "content":[{"type":"output_text", "text":BODY}]}}),
            serde_json::json!({"type":"event_msg", "payload":{"type":"task_complete", "last_agent_message":BODY}}),
        ],
        Turn::Task => vec![
            task_note(),
            assistant,
            serde_json::json!({"type":"result", "result":BODY}),
        ],
    };
    if matches!(turn, Turn::LateCodex) {
        let id = "late-e2e-turn";
        rows[1]["payload"]["turn_id"] = serde_json::json!(id);
        rows.insert(
            0,
            serde_json::json!({"type":"session_meta", "payload":{"id":"e2e"}}),
        );
        rows.insert(1, serde_json::json!({"type":"event_msg", "payload":{"type":"task_started", "turn_id":id}}));
    }
    rows.iter().map(|row| format!("{row}\n")).collect()
}

fn task_note() -> serde_json::Value {
    serde_json::json!({"type":"system", "subtype":"task_notification", "task_id":"e2e-task",
        "tool_use_id":"e2e-tool", "status":"completed", "summary":"background work", "task_notification_kind":"background"})
}

struct CardTransport;
impl cards::TaskCardTransport for CardTransport {
    async fn post_card(
        &self,
        _: &cards::CardBot,
        _: u64,
        _: &str,
        _: &str,
    ) -> Result<u64, cards::TaskCardTransportError> {
        Ok(90001)
    }
    async fn edit_card(
        &self,
        _: &cards::CardBot,
        _: u64,
        _: u64,
        _: &str,
    ) -> Result<(), cards::TaskCardTransportError> {
        panic!("a confirmed task card needs no edit")
    }
}

fn snapshot(path: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut result = BTreeMap::new();
    if path.exists() {
        for entry in std::fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                result.extend(snapshot(&path));
            } else {
                result.insert(path.clone(), std::fs::read(path).unwrap());
            }
        }
    }
    result
}

async fn run(turn: Turn) {
    let root = PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
    let runtime = root.join("runtime");
    let channel_id = 640010;
    let codex = matches!(turn, Turn::Codex | Turn::LateCodex);
    let (provider, shadow, kind) = if codex {
        (
            ProviderKind::Codex,
            ShadowProvider::Codex,
            RuntimeHandoffKind::CodexTui,
        )
    } else {
        (
            ProviderKind::Claude,
            ShadowProvider::Claude,
            RuntimeHandoffKind::ClaudeTui,
        )
    };
    let binding = if codex {
        super::super::tests::matched_codex(&channel_id.to_string())
    } else {
        matched(&channel_id.to_string())
    };
    let source = PathBuf::from(&binding.expected_rollout_path);
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "").unwrap();
    let session = &binding.expected_session_name;
    let generation_path = session_host::session_temp_path(session, "generation");
    std::fs::create_dir_all(Path::new(&generation_path).parent().unwrap()).unwrap();
    std::fs::write(&generation_path, b"e2e-generation").unwrap();
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
        session,
        crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: kind,
            output_path: binding.expected_rollout_path.clone(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some("e2e".into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    let started = "2026-09-29T00:00:00Z";
    let mut row = inflight_with_identity_offset(channel_id, session, 710, started, Some(0));
    row.provider = provider.as_str().to_owned();
    row.set_relay_owner_kind(RelayOwnerKind::SessionBoundRelay);
    row.current_msg_id = 88010;
    crate::services::discord::inflight::save_inflight_state(&row).unwrap();
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
    let registry = Arc::new(HealthRegistry::new());
    registry
        .register(provider.as_str().into(), shared.clone())
        .await;
    if matches!(turn, Turn::Task) {
        let context =
            cards::TaskNotificationContext::from_stream_json(&task_note(), &StreamLineState::new())
                .unwrap();
        let clients = cards::CardDeliveryClients::new([cards::CardBot::new(
            cards::provider_bot_key(provider.as_str()),
            shared.serenity_http_or_token_fallback().unwrap(),
        )]);
        let event = context.to_event(channel_id, provider.as_str(), session);
        let card = cards::ensure_card_with_shared(
            &shared,
            &clients,
            &CardTransport,
            &event,
            cards::EnsureIntent::Promotion,
        )
        .await
        .unwrap();
        assert_eq!(card.message_id, 90001);
    }
    let gateway = Arc::new(RelayContractFakeGateway::edited());
    let mut sink = SessionBoundDiscordRelaySink::new(registry);
    sink.test_gateway = Some(gateway.clone());
    let writer = (!matches!(turn, Turn::LateCodex))
        .then(|| writer::WriterFixture::new(&root, &source, shadow, channel_id, session));
    let payload = transcript(turn);
    std::fs::write(&source, &payload).unwrap();
    let end = payload.len() as u64;
    let mut frame = terminal_frame_offset(&binding, &payload, 1, end, 710, started, Some(0));
    frame.relay_generation_mtime_ns = Some(dr::current_generation_mtime_ns(session));
    if codex {
        use crate::services::cluster::stream_relay::SourceFileIdentity;
        use crate::services::discord::delivery_lease_cell::source_epoch_observer;
        let file = std::fs::File::open(&source).unwrap();
        let witness = crate::services::discord::tmux::tmux_output_stream::watcher_source_witness(
            &provider,
            session,
            source.to_str().unwrap(),
        )
        .unwrap();
        frame.relay_source_stamp = Some(
            source_epoch_observer::source_stamp(
                session,
                witness,
                SourceFileIdentity::from_open_file(&file),
            )
            .unwrap(),
        );
    }
    let Some(writer) = writer else {
        let leg = Leg {
            channel: channel_id,
            binding,
            body: BODY.into(),
            gateway,
            sink,
        };
        return late_codex(&root, &shared, &leg, &frame).await;
    };
    let paths = [
        runtime.join("discord_pending_queue"),
        runtime.join("last_message"),
        crate::services::discord::settings::channel_upload_dir(ChannelId::new(channel_id)).unwrap(),
    ];
    let queue = paths[0]
        .join(provider.as_str())
        .join(&shared.token_hash)
        .join(format!("{channel_id}.json"));
    let checkpoint = paths[1]
        .join(provider.as_str())
        .join(format!("{channel_id}.txt"));
    let upload = paths[2].join("retained.txt");
    for (path, bytes) in [
        (&queue, b"[]".as_slice()),
        (&checkpoint, b"700".as_slice()),
        (&upload, b"retained attachment".as_slice()),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    let before = paths.each_ref().map(|p| snapshot(p));
    if matches!(turn, Turn::Task) {
        let _pending = cutover::test_override::force_candidates(&[(channel_id, kind)]);
        assert_eq!(
            sink.deliver(&frame).await.unwrap(),
            RelaySinkOutcome::TerminalNotDelivered
        );
        assert_eq!(shared.committed_relay_offset(ChannelId::new(channel_id)), 0);
    }
    let _delegated = cutover::test_override::force_channels(&[(channel_id, kind)]);
    for _ in 0..2 {
        assert_eq!(
            sink.deliver(&frame).await.unwrap(),
            RelaySinkOutcome::TerminalDelivered
        );
    }
    assert_eq!(
        (
            gateway.send_calls.load(Ordering::Acquire),
            gateway.replace_calls.load(Ordering::Acquire)
        ),
        (0, 0),
        "Legacy must consume without writing the body"
    );
    assert_eq!(
        dr::effective_committed_offset(
            &shared,
            &provider,
            ChannelId::new(channel_id),
            session,
            Some(end)
        ),
        end
    );
    assert!(
        dr::read_record(&provider, channel_id)
            .and_then(|record| record.delivered_frontier)
            .is_none(),
        "consumption is not delivery evidence"
    );
    assert_eq!(paths.each_ref().map(|p| snapshot(p)), before);
    let (stop, actor) = writer.start();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert!(
        writer.posts().is_empty(),
        "the gateway has not been acquired"
    );
    assert_eq!(
        writer.channel().cursors().next().unwrap().captured_through,
        end
    );
    let mut stored = writer.channel();
    let source_id = stored.cursors().next().unwrap().source.clone();
    let mut captured = Vec::new();
    stored
        .for_each_frame(&source_id, |frame, _| match frame {
            crate::services::tui_o::store::spool::SpoolFrame::Record(record) => {
                captured.extend(record.line);
                captured.push(b'\n');
            }
            _ => panic!("complete fixture records cannot be skipped"),
        })
        .unwrap();
    assert_eq!(
        captured,
        payload.as_bytes(),
        "O durably captured its own source"
    );
    writer.acquired();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    stop.send(true).unwrap();
    actor.await.unwrap();
    let expected = if codex {
        vec![BODY]
    } else {
        vec![BODY, TURN_DONE]
    };
    assert_eq!(
        writer.posts(),
        expected,
        "O delivers the exact consumed body and only its eligible turn summary once"
    );
    assert_eq!(paths.each_ref().map(|p| snapshot(p)), before);
}

#[tokio::test(start_paused = true)]
async fn codex_late_eof_waits_for_a_held_answer_then_adopts_without_reposting() {
    if isolated("codex_late_eof_waits_for_a_held_answer_then_adopts_without_reposting") {
        run(Turn::LateCodex).await;
    }
}

async fn late_codex(
    root: &Path,
    shared: &Arc<crate::services::discord::SharedData>,
    leg: &Leg,
    frame: &StreamFrame,
) {
    use crate::services::discord::recovery_engine::recover_idle_partial_response_from_ready_source as recover;
    use crate::services::tui_o::channel_policy::{self, Adoption, BootChannels};
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::store::OStore;
    use crate::services::tui_o::writer::host::{self, HostParts, Readiness, test_io::TestHost};

    let channel = leg.channel;
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id":"w", "name":"W", "channels":{"codex":{"id":channel.to_string(),"runtime":"tui"}}}],
        "tui_o": {"writer":{"channels":[channel],"late_adopt":true},"turn":{"channels":[channel]}}
    })).unwrap();
    let boot = BootChannels::validate(&config)
        .unwrap()
        .seeded_for_test(&config, |channels, _| {
            Ok(channel_policy::stored(Some(root), channels))
        })
        .unwrap();
    let candidate = boot.candidate(channel).unwrap().clone();
    assert!(candidate.late_adopt_origin());
    let _reserved = cutover::test_override::force_boot(boot);
    let io = TestHost::new([(channel, leg.source())]);
    io.sessions
        .lock()
        .unwrap()
        .insert(channel, leg.binding.expected_session_name.clone());
    *io.custody.lock().unwrap() = Some(crate::services::discord::runtime_bootstrap::local_custody);
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let tasks = host::start(ShadowProvider::Codex, true, || HostParts {
        io: io.clone(),
        runtime_root: Some(root.to_owned()),
        gate: gate.clone(),
        readiness: Arc::new(Readiness::default()),
    });
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(candidate.peek(), Adoption::Deferred);
    assert_eq!(
        leg.sink.deliver(frame).await.unwrap(),
        RelaySinkOutcome::TerminalNotDelivered
    );
    let row = inflight::load_inflight_state(&ProviderKind::Codex, channel).unwrap();
    assert!(row.requires_pinned_terminal_recovery());
    assert_eq!(row.full_response, leg.body);
    tokio::time::sleep(Duration::from_secs(39 * 60)).await;
    assert_eq!(candidate.peek(), Adoption::Deferred);
    tokio::time::sleep(Duration::from_secs(2 * 60)).await;
    let init = || OStore::existing(root).unwrap().read_init(channel).unwrap();
    assert!(
        init().is_none(),
        "EOF skipped the unpublished answer: {:?}",
        candidate.peek()
    );
    assert_eq!(leg.legacy_posts(), 0);
    assert!(io.posts.to(channel).is_empty());
    let path = Path::new(&leg.binding.expected_rollout_path);
    let http = shared.serenity_http_or_token_fallback().unwrap();
    let publish = || recover(&http, shared, &row, path, &*leg.gateway);
    assert!(publish().await);
    assert_eq!(leg.legacy_posts(), 1);
    assert!(!publish().await);
    assert!(inflight::load_inflight_state(&ProviderKind::Codex, channel).is_none());
    tokio::time::sleep(Duration::from_secs(41 * 60)).await;
    assert_eq!(
        candidate.peek(),
        Adoption::Committed,
        "{:?}",
        io.alarms.0.lock().unwrap()
    );
    assert_eq!(init().unwrap().sources[0].delivery_start, row.last_offset);
    assert_eq!(leg.legacy_posts(), 1);
    assert!(io.posts.to(channel).is_empty());
    tasks.iter().for_each(tokio::task::JoinHandle::abort);
}

#[tokio::test(start_paused = true)]
async fn codex_consumed_body_reaches_o_transport_once() {
    if isolated("codex_consumed_body_reaches_o_transport_once") {
        run(Turn::Codex).await;
    }
}

#[tokio::test(start_paused = true)]
async fn task_consumed_body_reaches_o_transport_once() {
    if isolated("task_consumed_body_reaches_o_transport_once") {
        run(Turn::Task).await;
    }
}

/// One Claude channel's empty transcript, relay binding, open turn and Legacy sink, with a body
/// no other channel carries.
struct Leg {
    channel: u64,
    binding: crate::services::cluster::session_matcher::MatchedChannel,
    body: String,
    gateway: Arc<RelayContractFakeGateway>,
    sink: SessionBoundDiscordRelaySink,
}

const STARTED: &str = "2026-09-30T00:00:00Z";

impl Leg {
    fn new(channel: u64, registry: &Arc<HealthRegistry>) -> Self {
        let binding = matched(&channel.to_string());
        let source = Path::new(&binding.expected_rollout_path);
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(source, "").unwrap();
        let session = &binding.expected_session_name;
        let generation = session_host::session_temp_path(session, "generation");
        std::fs::create_dir_all(Path::new(&generation).parent().unwrap()).unwrap();
        std::fs::write(&generation, b"e2e-generation").unwrap();
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            session,
            crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: binding.expected_rollout_path.clone(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some("e2e".into()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        let mut row = inflight_with_identity_offset(channel, session, 710, STARTED, Some(0));
        row.set_relay_owner_kind(RelayOwnerKind::SessionBoundRelay);
        row.current_msg_id = 88010;
        crate::services::discord::inflight::save_inflight_state(&row).unwrap();
        let gateway = Arc::new(RelayContractFakeGateway::edited());
        let mut sink = SessionBoundDiscordRelaySink::new(Arc::clone(registry));
        sink.test_gateway = Some(gateway.clone());
        let body = format!("raw unit of channel {channel}");
        Self {
            channel,
            binding,
            body,
            gateway,
            sink,
        }
    }

    fn source(&self) -> crate::services::tui_o::shadow::SourceId {
        let path = Path::new(&self.binding.expected_rollout_path);
        crate::services::tui_o::shadow::binding_reader::source_id_for("e2e", path).unwrap()
    }

    /// Writes the turn's one assistant unit and hands the terminal frame to the Legacy sink.
    async fn finish_turn(&self) -> Result<RelaySinkOutcome, RelaySinkError> {
        let text = &self.body;
        let rows = [
            serde_json::json!({"type":"assistant", "uuid":"row-answer", "apiBlockIndex":0,
                "message":{"id":"answer", "content":[{"type":"text", "text":text}]}}),
            serde_json::json!({"type":"result", "result":text}),
        ];
        let payload: String = rows.iter().map(|row| format!("{row}\n")).collect();
        std::fs::write(&self.binding.expected_rollout_path, &payload).unwrap();
        let end = payload.len() as u64;
        let binding = &self.binding;
        let mut frame = terminal_frame_offset(binding, &payload, 1, end, 710, STARTED, Some(0));
        let session = &binding.expected_session_name;
        frame.relay_generation_mtime_ns = Some(dr::current_generation_mtime_ns(session));
        self.sink.deliver(&frame).await
    }

    /// Body-carrying Legacy transport calls: a new message or an edited placeholder.
    fn legacy_posts(&self) -> u64 {
        let sent = self.gateway.send_calls.load(Ordering::Acquire);
        sent + self.gateway.replace_calls.load(Ordering::Acquire)
    }
}

/// Two Claude channels, one turn each, with `selected` as the writer list and the writer on:
/// each unit must reach Discord exactly once, through O only on a selected channel.
async fn run_canary_pair(selected: &[u64]) {
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::writer::host::{self, HostParts, Readiness, test_io::TestHost};
    let root = PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
    let registry = Arc::new(HealthRegistry::new());
    registry.register("claude".into(), shared.clone()).await;
    let legs = [Leg::new(640020, &registry), Leg::new(640021, &registry)];
    let owned: Vec<_> = selected
        .iter()
        .map(|&c| (c, RuntimeHandoffKind::ClaudeTui))
        .collect();
    // A canary list is injected; the empty case relies on what the boot install left.
    let _selected =
        (!selected.is_empty()).then(|| cutover::test_override::force_candidates(&owned));
    let io = TestHost::new(legs.iter().map(|leg| (leg.channel, leg.source())));
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let parts = || HostParts {
        io: Arc::clone(&io),
        runtime_root: Some(root.clone()),
        gate: Arc::clone(&gate),
        readiness: Arc::new(Readiness::default()),
    };
    let hosts = host::start(ShadowProvider::Claude, true, parts);
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    for leg in &legs {
        let outcome = leg.finish_turn().await;
        assert!(
            matches!(outcome, Ok(RelaySinkOutcome::TerminalDelivered)),
            "{} body must be delivered, not held: {outcome:?}",
            leg.channel
        );
    }
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    for leg in &legs {
        // The oracle is the raw list, not the ownership helper under test.
        let via_o = u64::from(selected.contains(&leg.channel));
        let o_posts = io.posts.to(leg.channel);
        let expected = if via_o == 1 {
            vec![leg.body.as_str(), TURN_DONE]
        } else {
            Vec::new()
        };
        assert_eq!(
            o_posts, expected,
            "the entire O transport is one body then one summary, or empty"
        );
        let o_units = o_posts
            .iter()
            .filter(|post| post.contains(&leg.body))
            .count() as u64;
        let counts = (o_units, leg.legacy_posts());
        assert_eq!(
            counts,
            (via_o, 1 - via_o),
            "O/Legacy posts of {}",
            leg.channel
        );
    }
    assert_eq!(*io.alarms.0.lock().unwrap(), []);
    hosts.iter().for_each(tokio::task::JoinHandle::abort);
}

#[tokio::test(start_paused = true)]
async fn a_canary_channel_posts_only_through_o_and_its_legacy_neighbour_only_through_legacy() {
    if isolated(
        "a_canary_channel_posts_only_through_o_and_its_legacy_neighbour_only_through_legacy",
    ) {
        run_canary_pair(&[640020]).await;
    }
}
