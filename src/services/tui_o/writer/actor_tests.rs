#[path = "recap_tests.rs"]
mod recap;
#[path = "restart_notice_actor_tests.rs"]
mod restart_notice;
use std::io::Write;
use std::path::{Path, PathBuf};
#[path = "tool_card_actor_tests.rs"]
mod tool_cards;
use super::super::actor::POLL_INTERVAL;
use super::super::binding::{
    BindingCause, BindingEvent, BindingEvents, BindingRecord, BindingTarget,
};
use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::capture::SourceCapture;
use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource, MAX_READ_BYTES, SourceId};
use crate::services::tui_o::writer::test_support::{
    Actor, FakeBindings, append, bound, halt, polls, row, spawn, spawn_as, spawn_with, startup_log,
    switched_over, switched_over_on,
};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

#[tokio::test(start_paused = true)]
async fn waiting_alarm_logs_replayed_piece_and_first_drain_refusal() {
    let prefix = row("before-observation", "before the switch");
    let (harness, path, source) = switched_over_on(8862001, &prefix);
    harness.gate.acquired();
    harness.lease.busy.store(true, Ordering::SeqCst);
    let bindings = Arc::new(FakeBindings::new());
    let mut binding = bound(
        1,
        None,
        BindingTarget::Source(source.clone()),
        BindingCause::Startup,
        None,
    );
    binding.channel_id = harness.channel_id;
    bindings.commit(binding);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    let held = row("held-observation", "body held by the lease");
    append(&path, &held);
    polls(3).await;
    halt(stop, task).await;

    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let _mode = crate::services::tui_o::turn_mode::TestConfirmation::new(harness.channel_id);
    bindings.fail(Some("binding history temporarily unavailable"));
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(2).await;
    let early = std::fs::read_to_string(log.path()).unwrap();
    assert!(early.contains("stage=\"first_drain\" status=\"ok\""));
    assert!(!early.contains("stage=\"resume_replay\""));
    bindings.fail(None);
    polls(2).await;
    tokio::time::advance(std::time::Duration::from_secs(301)).await;
    polls(2).await;
    halt(stop, task).await;

    let log = std::fs::read_to_string(log.path()).unwrap();
    let hash = hex::encode(Sha256::digest(b"held-observation:0"));
    let alarm = harness
        .alarms
        .taken()
        .into_iter()
        .find_map(|alarm| match alarm {
            WriterAlarm::WaitingTooLong {
                incident,
                ready: 1,
                prepared: None,
            } => Some(incident),
            _ => None,
        })
        .expect("the held replay exceeds the ready wait");
    let drain = log
        .lines()
        .find(|line| line.contains("first_drain_branch=\"delivery_lease\""))
        .expect("first drain names the lease refusal");
    let waiting = log
        .lines()
        .find(|line| line.contains("waiting_too_long ready piece"))
        .expect("waiting alarm has a piece diagnostic");
    for line in [drain, waiting] {
        assert!(line.contains(&hash), "{line}");
        assert!(line.contains("unit_kind=Body"), "{line}");
        assert!(line.contains("piece_index=0"), "{line}");
        assert!(
            line.contains(&format!("source_session=\"{}\"", source.session_id)),
            "{line}"
        );
        assert!(
            line.contains(&format!("record_start={}", prefix.len())),
            "{line}"
        );
        assert!(
            line.contains(&format!("record_end={}", prefix.len() + held.len())),
            "{line}"
        );
        assert!(!line.contains("held-observation:0"), "{line}");
    }
    assert!(
        drain.contains("first_drain_step=Some(LeaseBusy)"),
        "{drain}"
    );
    assert!(waiting.contains(&alarm), "{waiting}");
}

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

const SAFETY_CLASSIFIER_NOTICE: &str = "⚠️ Claude 안전 검토로 응답이 중단되었습니다. 막힌 메시지는 다음 요청에 포함되지 않으니 표현을 바꿔 이어서 입력해 주세요.";

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn safety_classifier_replay_closes_only_its_turn_and_posts_once() {
    use crate::services::agent_protocol::NativeTerminalKind;
    use crate::services::claude::herdr_turn::HerdrTurnLines;
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::shadow::SourceBinding;
    use crate::services::tui_o::writer::input_facts::{InputFacts, TurnState};
    use crate::services::tui_turn_state::{
        jsonl_completion_scan_idle, observe_claude_jsonl_running_turn_state,
        observe_claude_jsonl_turn_state,
    };
    use serde_json::json;

    const QUOTE: &str = "Your response above was stopped by a safety classifier";

    let (harness, path, source) = switched_over(b"");
    harness.gate.acquired();
    let mut facts = InputFacts::open(SourceBinding {
        channel_id: harness.channel_id,
        provider: ShadowProvider::Claude,
        source: source.clone(),
    })
    .unwrap();
    let (tx, _rx) = std::sync::mpsc::channel();
    let mut reader = HerdrTurnLines::default();
    let prompt = |id| {
        json!({"type":"user", "uuid":id, "sessionId":"s1",
        "message":{"role":"user", "content":QUOTE}})
    };
    let refusal = |id, target| {
        json!({"type":"system", "subtype":"model_refusal_no_fallback",
        "uuid":id, "isSidechain":false, "sessionId":"s1", "content":"",
        "refusedUserMessageUuid":target})
    };
    let replay = |row: &serde_json::Value, reader: &mut HerdrTurnLines| {
        let line = row.to_string();
        append(&path, format!("{line}\n").as_bytes());
        assert!(reader.process_for_test(&line, &tx));
    };

    let old = [prompt("old"), refusal("old-stop", "old")];
    for record in old {
        append(&path, format!("{record}\n").as_bytes());
    }
    let mut capture = SourceCapture::open(source, 0).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("old spool capture failed");
    };
    harness
        .channel()
        .append_spool(&batch, &capture.prefix_hash())
        .unwrap();
    let spool = ledger_path(&harness).parent().unwrap().join("spool");
    let segment = std::fs::read_dir(spool)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "seg"))
        .unwrap();
    let bytes = std::fs::read(&segment).unwrap();
    let split = bytes.iter().position(|byte| *byte == b'\n').unwrap();
    let mut header: serde_json::Value = serde_json::from_slice(&bytes[..split]).unwrap();
    header["identity_version"] = 10.into();
    std::fs::write(
        segment,
        [
            serde_json::to_vec(&header).unwrap(),
            bytes[split..].to_vec(),
        ]
        .concat(),
    )
    .unwrap();
    let (stop, task) = spawn(harness.writer());
    polls(3).await;
    assert!(harness.port.posts().is_empty());

    append(
        &path,
        format!("{}\n{{\"type\":\"result\"}}\n", prompt("earlier")).as_bytes(),
    );
    replay(&prompt("current"), &mut reader);
    replay(
        &json!({"type":"user", "uuid":"tool-output", "message":{"role":"user",
        "content":[{"type":"tool_result", "tool_use_id":"tool-1", "content":QUOTE}]}}),
        &mut reader,
    );
    for index in 0..8 {
        replay(
            &json!({"type":"user", "uuid":format!("tool-{index}"),
            "message":{"role":"user", "content":[{
                "type":"tool_result", "tool_use_id":"tool-1", "content":"x".repeat(12 * 1024)
            }]}}),
            &mut reader,
        );
    }
    replay(&refusal("foreign-stop", "earlier"), &mut reader);
    assert!(!jsonl_completion_scan_idle(&ProviderKind::Claude, &path));
    let line = refusal("own-stop", "current").to_string();
    let (beginning, end) = line.split_at(line.len() - 1);
    append(&path, beginning.as_bytes());
    assert!(reader.process_for_test(beginning, &tx));
    polls(3).await;
    assert!(matches!(
        facts.poll(MAX_READ_BYTES).unwrap().state,
        TurnState::Open { .. }
    ));
    assert_eq!(reader.terminal(), None);
    assert!(!jsonl_completion_scan_idle(&ProviderKind::Claude, &path));
    assert!(harness.port.posts().is_empty());

    append(&path, format!("{end}\n").as_bytes());
    assert!(reader.process_for_test(&line, &tx));
    let api = json!({"type":"assistant", "uuid":"api-refusal", "sessionId":"s1",
        "isApiErrorMessage":true, "message":{"role":"assistant", "stop_reason":"refusal",
        "content":[{"type":"text", "text":"API Error: blocked"}]}});
    replay(&api, &mut reader);
    polls(3).await;
    assert_eq!(
        (
            reader.terminal(),
            facts.poll(MAX_READ_BYTES).unwrap().state,
            facts.last_close_aborted(),
            harness.port.posts()
        ),
        (
            Some(NativeTerminalKind::Aborted),
            TurnState::Idle,
            Some(true),
            vec![SAFETY_CLASSIFIER_NOTICE.to_owned()]
        ),
    );
    assert!(jsonl_completion_scan_idle(&ProviderKind::Claude, &path));
    assert_eq!(
        observe_claude_jsonl_turn_state(&path),
        crate::services::tui_turn_state::TuiTurnState::Idle
    );
    assert_eq!(
        observe_claude_jsonl_running_turn_state(&path),
        crate::services::tui_turn_state::TuiTurnState::Idle
    );
    halt(stop, task).await;

    let (stop, task) = spawn(harness.writer());
    let mut next = HerdrTurnLines::default();
    replay(&prompt("next"), &mut next);
    replay(&refusal("own-stop", "current"), &mut next);
    replay(&api, &mut next);
    polls(3).await;
    assert_eq!(
        facts.poll(MAX_READ_BYTES).unwrap().state,
        TurnState::Open {
            native_turn_id: Some("next".into())
        }
    );
    assert_eq!(next.terminal(), None);
    assert!(!jsonl_completion_scan_idle(&ProviderKind::Claude, &path));
    append(&path, &row("next-answer", "next answer"));
    polls(3).await;
    assert_eq!(
        harness.port.posts(),
        [SAFETY_CLASSIFIER_NOTICE, "next answer"]
    );
    assert!(harness.alarms.taken().is_empty());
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

#[tokio::test(start_paused = true)]
async fn unplaced_resume_chrome_alarms_without_stopping_but_a_body_still_halts() {
    for with_body in [false, true] {
        let (harness, path, _) = switched_over(&row("m0", "before the switch"));
        harness.gate.acquired();
        let (stop, task) = spawn(harness.writer());
        let last = if with_body {
            "Unplaced assistant output."
        } else {
            "No response requested."
        };
        let synthetic = serde_json::json!({
            "type": "assistant",
            "uuid": "u-resume",
            "message": {"model":"<synthetic>", "role":"assistant", "content":[
                {"type":"text", "text":"No response requested."},
                {"type":"text", "text":last}
            ]}
        });
        append(&path, format!("{synthetic}\n").as_bytes());
        append(&path, &row("m1", "later authoritative body"));
        polls(3).await;
        if with_body {
            assert!(matches!(
                harness.alarms.taken().as_slice(),
                [WriterAlarm::SchemaBlocked { .. }]
            ));
            assert!(harness.port.posts().is_empty());
            assert!(task.await.unwrap().is_some());
        } else {
            assert!(matches!(
                harness.alarms.taken().as_slice(),
                [WriterAlarm::ResumeChromeSkipped { .. }]
            ));
            assert_eq!(harness.port.posts(), ["later authoritative body"]);
            halt(stop, task).await;
        }
    }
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

#[path = "rotation_tests.rs"]
pub(crate) mod rotation;

#[path = "unpinned_past_tests.rs"]
mod unpinned_past;

#[path = "drain_projection_tests.rs"]
mod drain_projection;

#[cfg(unix)]
#[path = "native_memo_actor_tests.rs"]
mod native_memo;
#[path = "operator_resume_actor_tests.rs"]
mod operator_resume;
