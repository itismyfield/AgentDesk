#[path = "recap_tests.rs"]
mod recap;
#[path = "restart_notice_actor_tests.rs"]
mod restart_notice;
use std::io::Write;
use std::path::{Path, PathBuf};
#[path = "tool_card_actor_tests.rs"]
mod tool_cards;
use super::super::actor::{POLL_INTERVAL, spawn_if_enabled};
use super::super::binding::{
    BindingCause, BindingEvent, BindingEvents, BindingRecord, BindingTarget,
};
use super::super::round_trip::{RoundTrip, cases, round_trip};
use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::capture::SourceCapture;
use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource, MAX_READ_BYTES, SourceId};
use crate::services::tui_o::writer::test_support::{
    Actor, FakeBindings, append, bound, event, halt, polls, row, spawn, spawn_as, spawn_with,
    startup_log, switched_over, switched_over_on, writer_over,
};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

#[tokio::test(start_paused = true)]
async fn the_actor_posts_each_unit_after_the_switch_once_even_across_a_restart() {
    let (harness, path, _) = switched_over(&row("m0", "before the switch"));
    harness.gate.acquired();
    let (stop, task) = spawn(harness.writer());
    append(&path, &row("m1", "first"));
    polls(3).await;
    append(&path, &row("m2", "second"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first", "second"]);
    halt(stop, task).await;
    let (stop, task) = spawn(harness.writer());
    append(&path, &row("m3", "third"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first", "second", "third"]);
    assert_eq!(harness.alarms.taken(), []);
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn local_retry_survives_actor_restart_and_keeps_following_work_behind_it() {
    let (harness, path, _) = switched_over(&row("m0", "before"));
    harness.gate.acquired();
    harness.port.say(BOT + 1, "history is readable");
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Unsent);
    let (stop, task) = spawn(harness.writer());
    append(&path, &row("m1", "보존할 본문 ```code```"));
    append(&path, &row("m2", "following"));
    for _ in 0..4000 {
        if harness
            .alarms
            .raised
            .lock()
            .unwrap()
            .iter()
            .any(|alarm| matches!(alarm, WriterAlarm::NotFound { .. }))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        harness
            .alarms
            .raised
            .lock()
            .unwrap()
            .iter()
            .any(|alarm| matches!(alarm, WriterAlarm::NotFound { .. }))
    );
    assert_eq!(harness.port.posts(), ["보존할 본문 ```code```"]);
    halt(stop, task).await;
    for _ in 0..3 {
        let (stop, task) = spawn(harness.writer());
        polls(70).await;
        halt(stop, task).await;
    }
    assert_eq!(
        harness.port.posts(),
        [
            "보존할 본문 ```code```",
            "보존할 본문 ```code```",
            "following"
        ]
    );
}

/// An assistant row holding a whole message, as Claude Code writes its blocks into one row.
fn whole_message(id: &str, content: serde_json::Value) -> Vec<u8> {
    let row = serde_json::json!({"type": "assistant", "uuid": format!("u-{id}"),
        "apiBlockIndex": 0, "message": {"id": id, "content": content}});
    let mut line = serde_json::to_vec(&row).unwrap();
    line.push(b'\n');
    line
}

fn thinking_then_tool(id: &str) -> Vec<u8> {
    let thinking = serde_json::json!({"type": "thinking", "thinking": "", "signature": "s"});
    let tool =
        serde_json::json!({"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {}});
    whole_message(id, serde_json::json!([thinking, thinking, tool]))
}

/// Native keys the ledger recorded excluded, in order.
fn excluded_keys(harness: &Harness) -> Vec<String> {
    let ledger = std::fs::read_to_string(ledger_path(harness)).unwrap();
    let entries = ledger.lines().filter_map(|line| {
        let entry = serde_json::from_str::<serde_json::Value>(line).unwrap()["entry"].clone();
        let key = entry["unit_key"]["native_key"].as_str().map(str::to_owned);
        key.filter(|_| entry["type"] == "excluded")
    });
    entries.collect()
}

/// Rows holding several blocks between one-block rows post each text block once and never stop.
#[tokio::test(start_paused = true)]
async fn a_whole_message_row_posts_each_block_once_without_stopping() {
    let (harness, path, _) = switched_over(&row("m0", "before the switch"));
    harness.gate.acquired();
    let (stop, task) = spawn(harness.writer());
    let tool =
        serde_json::json!({"type": "tool_use", "id": "toolu_2", "name": "Read", "input": {}});
    let texts = serde_json::json!([{"type": "text", "text": "third a"}, tool,
        {"type": "text", "text": "third b"}]);
    for line in [
        row("m1", "first"),
        thinking_then_tool("m2"),
        whole_message("m3", texts),
        row("m4", "fourth"),
    ] {
        append(&path, &line);
    }
    polls(3).await;
    assert!(!task.is_finished(), "the actor keeps running");
    assert_eq!(
        harness.port.posts(),
        [
            "first",
            "-# ▸ Bash  ?",
            "third a",
            "-# ▸ Read  ?",
            "third b",
            "fourth"
        ]
    );
    assert_eq!(excluded_keys(&harness), ["m1:0#turn", "m2:2", "m3:1"]);
    assert_eq!(harness.alarms.taken(), []);
    halt(stop, task).await;
}

/// A store left by a writer that stopped on a whole-message row, its rows spooled past the
/// cursor, resumes from the spool: rows after the stop post once and earlier posts never repeat.
#[tokio::test(start_paused = true)]
async fn a_channel_stopped_on_a_whole_message_row_resumes_from_its_spool_once() {
    let (harness, path, _) = switched_over(&row("m0", "before the switch"));
    harness.gate.acquired();
    let (stop, task) = spawn(harness.writer());
    append(&path, &row("m1", "first"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first"]);
    halt(stop, task).await;
    append(
        &path,
        &[thinking_then_tool("m2"), row("m3", "after")].concat(),
    );
    let mut channel = harness.channel();
    let cursor = channel.cursors().next().unwrap().clone();
    let (source, through) = (cursor.source.clone(), cursor.captured_through);
    let mut capture = SourceCapture::reopen(source, through, &cursor.prefix_hash).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("capture failed")
    };
    channel
        .append_spool(&batch, &capture.prefix_hash())
        .unwrap();
    drop(channel);
    let (stop, task) = spawn(harness.writer());
    append(&path, &row("m4", "live"));
    polls(3).await;
    assert_eq!(
        harness.port.posts(),
        ["first", "-# ▸ Bash  ?", "after", "live"]
    );
    assert_eq!(excluded_keys(&harness), ["m1:0#turn", "m2:2"]);
    halt(stop, task).await;
    let (stop, task) = spawn(harness.writer());
    polls(3).await;
    assert_eq!(
        harness.port.posts(),
        ["first", "-# ▸ Bash  ?", "after", "live"]
    );
    assert_eq!(harness.alarms.taken(), []);
    halt(stop, task).await;
}

/// A cold resume of an interrupted turn writes a synthetic "No response requested." row; the
/// actor records it excluded and posts only the next turn's answer.
#[tokio::test(start_paused = true)]
async fn a_resumed_sessions_synthetic_chrome_is_excluded_and_the_next_answer_posts() {
    let (harness, path, _) = switched_over(&row("m0", "before the switch"));
    harness.gate.acquired();
    let (stop, task) = spawn(harness.writer());
    let interrupted = serde_json::json!({"type": "user", "uuid": "u-int", "message": {
        "role": "user", "content": [{"type": "text",
        "text": "[Request interrupted by user for tool use]"}]}});
    let chrome = serde_json::json!({"type": "assistant", "uuid": "u-synthetic",
        "isApiErrorMessage": false, "message": {"id": "e785b300", "model": "<synthetic>",
        "role": "assistant", "content": [{"type": "text", "text": "No response requested."}]}});
    let prompt = serde_json::json!({"type": "user", "uuid": "u-q", "message": {
        "role": "user", "content": "응답에 정확히 한 줄로 [E2E:E1:OK]"}});
    for record in [interrupted, chrome, prompt] {
        let mut line = serde_json::to_vec(&record).unwrap();
        line.push(b'\n');
        append(&path, &line);
    }
    append(&path, &row("msg_e1", "[E2E:E1:OK]"));
    polls(3).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), ["[E2E:E1:OK]"]);
    assert_eq!(harness.alarms.taken(), []);
    let ledger = std::fs::read_to_string(ledger_path(&harness)).unwrap();
    let entries: Vec<serde_json::Value> = ledger
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["entry"].clone())
        .collect();
    let of_type = |kind: &'static str| entries.iter().filter(move |e| e["type"] == kind);
    let prepared: Vec<_> = of_type("prepared").map(|e| e["payload"].clone()).collect();
    assert_eq!(prepared, ["[E2E:E1:OK]"]);
    let excluded: Vec<_> = of_type("excluded")
        .map(|e| (e["unit_key"]["native_key"].clone(), e["reason"].clone()))
        .collect();
    assert_eq!(
        excluded,
        [
            (
                "u-synthetic".into(),
                "claude_synthetic_resume_chrome".into()
            ),
            ("msg_e1:0#turn".into(), "turn_summary_open".into())
        ]
    );
}

#[derive(Clone, Default)]
struct WaitingAlarms {
    raised: Arc<Mutex<Vec<WriterAlarm>>>,
    cleared: Arc<AtomicUsize>,
    active: Arc<AtomicBool>,
}

impl AlarmSink for WaitingAlarms {
    fn raise(&self, _channel: u64, alarm: WriterAlarm) {
        if matches!(alarm, WriterAlarm::WaitingTooLong { .. }) {
            self.active.store(true, Ordering::SeqCst);
            self.raised.lock().unwrap().push(alarm);
        }
    }

    fn waiting_cleared(&self, _channel: u64) {
        if self.active.swap(false, Ordering::SeqCst) {
            self.cleared.fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn spawn_waiting(
    harness: &Harness,
    utc: DateTime<Utc>,
) -> (WaitingAlarms, watch::Sender<bool>, Actor) {
    let alarms = WaitingAlarms::default();
    let (stop, task) = spawn_waiting_sink(harness, utc, alarms.clone());
    (alarms, stop, task)
}

fn spawn_waiting_sink<A: AlarmSink + 'static>(
    harness: &Harness,
    utc: DateTime<Utc>,
    alarms: A,
) -> (watch::Sender<bool>, Actor) {
    let channel = harness.channel();
    let bindings = Arc::new(FakeBindings::new());
    for (seq, source) in (1..).zip(channel.cursors().map(|c| c.source.clone())) {
        let mut event = bound(
            seq,
            None,
            BindingTarget::Source(source),
            BindingCause::Startup,
            None,
        );
        event.channel_id = harness.channel_id;
        bindings.commit(event);
    }
    let writer = ChannelWriter::new(
        channel,
        harness.gate.clone(),
        harness.port.clone(),
        harness.lease.clone(),
        alarms,
    );
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(super::super::actor::run_channel_at(
        writer,
        ShadowProvider::Claude,
        bindings,
        stopped,
        utc,
    ));
    (stop, task)
}

async fn waiting_poll(stop: &watch::Sender<bool>, elapsed: std::time::Duration) {
    tokio::time::advance(elapsed).await;
    // Wake a real actor poll at sub-second boundaries without changing its stop decision.
    stop.send_replace(false);
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
}

#[path = "rotation_tests.rs"]
pub(crate) mod rotation;

#[path = "unpinned_past_tests.rs"]
mod unpinned_past;

#[path = "drain_projection_tests.rs"]
mod drain_projection;

async fn held_actor_preserves_cursor_and_owed_output(allowed_new_source: bool) {
    use crate::services::tui_prompt_dedupe::{
        self as dedupe,
        binding_context::{BindingContext, PreparedIncarnation},
    };
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (_context_root, _env) =
        dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    dedupe::reset_state_for_tests();
    dedupe::binding_events::set_test_root(Some(_context_root.path()));
    let native = |kind: &str, payload: serde_json::Value| {
        format!("{}\n", serde_json::json!({"type":kind,"payload":payload})).into_bytes()
    };
    let message = |id: &str, text: &str| {
        native(
            "response_item",
            serde_json::json!({
                "type":"message","role":"assistant","id":id,
                "content":[{"type":"output_text","text":text}]
            }),
        )
    };
    let turn = |kind: &str| native("event_msg", serde_json::json!({"type":kind,"turn_id":"t1"}));
    let (harness, path, _) = switched_over(b"");
    harness.gate.acquired();
    let mut writer = harness.writer();
    let bindings = startup_log(&mut writer);
    for line in [
        turn("task_started"),
        message("m1", "already owed"),
        turn("task_complete"),
    ] {
        append(&path, &line);
    }
    let tmux = format!("o-held-{}", uuid::Uuid::new_v4().simple());
    super::super::actor::exercise_held_actor_for_tests(
        writer,
        ShadowProvider::Codex,
        bindings,
        || {
            let context = BindingContext {
                schema: 1,
                provider: "codex".into(),
                created_at: Utc::now(),
                execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
                tmux_session: tmux.clone(),
                channel_id: Some(CHANNEL),
                owner_runtime_root: crate::services::tmux_common::current_tmux_owner_marker(),
                host: None,
                expected_native_session_id: None,
                launch_mode: "fresh".into(),
                provider_root: Some(_context_root.path().canonicalize().unwrap()),
                first_prompt_digest: None,
                source_policy: Some("verified".into()),
                resume_start: None,
            };
            PreparedIncarnation::create(context.clone()).unwrap();
            let marker = crate::services::tmux_common::session_temp_path(&tmux, "spawn_nonce");
            std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(marker, &context.execution_nonce).unwrap();
            dedupe::register_tmux_channel(&tmux, CHANNEL);
            if allowed_new_source {
                use dedupe::binding_context::{BINDING_HEADER, CapturedContext, HookBindingEnvelope, ObservedHookProcess};
                let id = "019e660d-4859-7522-9cee-8ba7c4e7c743";
                let proof_path = context.provider_root.as_ref().unwrap().join(format!("rollout-{id}.jsonl"));
                let timestamp = (context.created_at + chrono::Duration::seconds(1)).to_rfc3339();
                let header = serde_json::json!({"type":"session_meta", "timestamp":timestamp,
                    "payload":{"id":id,"timestamp":timestamp,"source":"cli",
                    "cwd":_context_root.path(),"originator":"codex_cli_rs"}});
                std::fs::write(&proof_path, format!("{header}\n")).unwrap();
                dedupe::set_codex_delivery_permission_for_tests(&context, dedupe::CodexDeliveryPermissionForTests::Allowed);
                let envelope = HookBindingEnvelope { context: CapturedContext::Captured(context.clone().into()), observed: ObservedHookProcess::default() };
                let mut headers = axum::http::HeaderMap::new();
                headers.insert(BINDING_HEADER, envelope.encode().unwrap().parse().unwrap());
                let ingress = crate::services::claude_tui::hook_server::observation_ingress::observe_binding_hook(
                    "codex", "session_start", Some(id), Some(id),
                    &serde_json::json!({"session_id":id,"transcript_path":proof_path,"source":"startup"}), &headers,
                );
                let fold = dedupe::binding_events::codex::read_ownership(&context);
                assert!(dedupe::runtime_binding_for_tmux_session(&tmux).is_some(), "new source must actually publish its Allowed proof: ingress={ingress:?}, fold={fold:?}");
                assert!(dedupe::codex_verified_channel_delivery_allowed(CHANNEL), "channel guard must pass so source identity is the only hold");
            }
            append(&path, &message("m2", "must remain uncaptured"));
        },
    )
    .await;
    assert!(
        harness.port.posts().is_empty(),
        "held actor must send nothing"
    );
    assert!(
        harness.alarms.taken().is_empty(),
        "permission hold must not alarm"
    );
    dedupe::reset_state_for_tests();
    dedupe::binding_events::set_test_root(None);
}

#[cfg(unix)]
#[path = "native_memo_actor_tests.rs"]
mod native_memo;
#[path = "operator_resume_actor_tests.rs"]
mod operator_resume;
