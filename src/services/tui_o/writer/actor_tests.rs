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

const NOTICE: &str = "Claude의 응답이 안전 분류기에 의해 중단되었습니다.";
const TASK: &str = "a7f6680e-1c83-41f1-a56f-aaa8ce886d43";
const NESTED: &str = "38ad55ec-98f6-491b-924f-7f3abe320098";
const TEXT: &str = "<task-notification><task-id>task-42</task-id><status>completed</status><summary>Done</summary></task-notification>";

fn refusal(id: &str, target: &str) -> serde_json::Value {
    serde_json::json!({"type":"system", "subtype":"model_refusal_no_fallback",
    "uuid":id, "isSidechain":false, "sessionId":"s1", "content":"",
    "refusedUserMessageUuid":target})
}
fn notification(id: &str, text: &str) -> serde_json::Value {
    serde_json::json!({"type":"user", "isMeta":true,
    "origin":{"kind":"task-notification"}, "uuid":id, "sessionId":"s1",
    "message":{"role":"user", "content":[{"type":"text", "text":text}]}})
}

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
    append(&path, b"\n \t\n");
    replay(&notification(NESTED, TEXT), &mut reader);
    replay(&refusal("nested-stop", NESTED), &mut reader);
    assert_eq!(reader.terminal(), None);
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
            vec![NOTICE.to_owned()]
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
    let mut owned = HerdrTurnLines::default();
    replay(
        &json!({"type":"system","subtype":"turn_duration","durationMs":1,"sessionId":"s1"}),
        &mut owned,
    );
    append(&path, b" \n\n");
    for incomplete in [
        format!("quoted: {TEXT}"),
        TEXT.trim_end_matches("</task-notification>").into(),
    ] {
        replay(&notification(TASK, &incomplete), &mut owned);
        replay(&refusal("incomplete", TASK), &mut owned);
        assert_eq!(owned.terminal(), None);
    }
    replay(&notification(TASK, TEXT), &mut owned);
    let mut foreign = refusal("foreign-task", TASK);
    foreign["sessionId"] = "another-session".into();
    replay(&foreign, &mut owned);
    assert_eq!(owned.terminal(), None);
    assert!(!jsonl_completion_scan_idle(&ProviderKind::Claude, &path));
    assert!(matches!(
        facts.poll(MAX_READ_BYTES).unwrap().state,
        TurnState::Open { .. }
    ));
    polls(3).await;
    assert_eq!(harness.port.posts(), [NOTICE]);

    let mut child = refusal("sidechain-stop", TASK);
    child["isSidechain"] = true.into();
    owned.process_for_test(&child.to_string(), &tx);
    assert_eq!(owned.terminal(), None);
    replay(&refusal("task-stop", TASK), &mut owned);
    polls(3).await;
    assert_eq!(owned.terminal(), None);
    assert_eq!(facts.poll(MAX_READ_BYTES).unwrap().state, TurnState::Idle);
    assert_eq!(facts.last_close_aborted(), Some(true));
    assert!(jsonl_completion_scan_idle(&ProviderKind::Claude, &path));
    assert_eq!(harness.port.posts(), [NOTICE, NOTICE]);
    halt(stop, task).await;

    let (stop, task) = spawn(harness.writer());
    let mut next = HerdrTurnLines::default();
    replay(&prompt("next"), &mut next);
    replay(&refusal("task-stop", TASK), &mut next);
    replay(&refusal("own-stop", "current"), &mut next);
    polls(3).await;
    assert_eq!(next.terminal(), None);
    assert!(!jsonl_completion_scan_idle(&ProviderKind::Claude, &path));
    append(&path, &row("next-answer", "next answer"));
    polls(3).await;
    assert_eq!(harness.port.posts(), [NOTICE, NOTICE, "next answer"]);
    assert!(harness.alarms.taken().is_empty());
    halt(stop, task).await;
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn classifier_replay_keeps_task_refusals_within_their_execution() {
    use crate::services::provider::ProviderKind;
    use crate::services::tui_turn_state::jsonl_completion_scan_idle;
    let mut child = refusal("sidechain-stop", TASK);
    child["isSidechain"] = true.into();
    for (label, next_nonce, expected) in [
        ("same", "first-execution", vec![NOTICE]),
        ("different", "later-execution", vec![]),
    ] {
        let (harness, path, source) = switched_over(b"");
        harness.gate.acquired();
        let bindings = Arc::new(FakeBindings::new());
        let event = |seq, cause, nonce: &str| {
            let mut event = bound(
                seq,
                (seq > 1).then_some(&source),
                BindingTarget::Source(source.clone()),
                cause,
                None,
            );
            event.channel_id = harness.channel_id;
            event.execution_nonce = nonce.into();
            event
        };
        bindings.commit(event(1, BindingCause::Startup, "first-execution"));
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        append(
            &path,
            format!("\n \t\n{}\n{child}\n", notification(TASK, TEXT)).as_bytes(),
        );
        polls(3).await;
        assert!(!jsonl_completion_scan_idle(&ProviderKind::Claude, &path));
        assert!(harness.port.posts().is_empty(), "{label}");
        bindings.commit(event(2, BindingCause::Resume, next_nonce));
        append(
            &path,
            format!("{}\n", refusal("task-stop", TASK)).as_bytes(),
        );
        polls(3).await;
        assert_eq!(harness.port.posts(), expected, "{label}");
        let stamp = chrono::Utc::now().to_rfc3339();
        let mut resumed = notification(NESTED, TEXT);
        resumed["timestamp"] = stamp.clone().into();
        let mut stop_row = refusal("resumed-stop", NESTED);
        stop_row["timestamp"] = stamp.into();
        append(&path, format!("{resumed}\n{stop_row}\n").as_bytes());
        append(&path, &row("after-binding", "after task"));
        polls(3).await;
        let mut resumed_posts = expected;
        resumed_posts.extend([NOTICE, "after task"]);
        assert_eq!(harness.port.posts(), resumed_posts, "{label}");
        halt(stop, task).await;
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn classifier_replay_requires_contiguous_evidence_and_a_known_boundary() {
    use crate::services::tui_o::shadow::{CapturedRecord, SourceBinding};
    use crate::services::tui_o::writer::{
        input_facts::InputFacts,
        pieces::{Derived, UnitDeriver},
    };
    use serde_json::json;
    let (harness, path, source) = switched_over(b"");
    harness.gate.acquired();
    let (stop, actor) = spawn(harness.writer());
    let id = "a7f6680e-1c83-41f1-a56f-aaa8ce886d43";
    let task = notification(
        id,
        "<task-notification><task-id>z</task-id><status>completed</status><summary>literal </summary> quoted</summary><result>example </result> value</result></task-notification>",
    );
    let refusal = refusal("stop", id);
    let init = b" \n\n";
    append(&path, init);
    let binding = SourceBinding {
        channel_id: harness.channel_id,
        provider: ShadowProvider::Claude,
        source,
    };
    let mut mid = InputFacts::open_at(binding.clone(), init.len() as u64).unwrap();
    let mut whole = InputFacts::open(binding).unwrap();
    append(&path, format!("{task}\n{refusal}\n").as_bytes());
    polls(3).await;
    mid.poll(MAX_READ_BYTES).unwrap();
    whole.poll(MAX_READ_BYTES).unwrap();
    assert_ne!(mid.last_close_aborted(), Some(true));
    assert_eq!(whole.last_close_aborted(), Some(true));
    assert_eq!(
        harness.port.posts(),
        ["Claude의 응답이 안전 분류기에 의해 중단되었습니다."]
    );
    halt(stop, actor).await;

    let record = |start: u64, line: Vec<u8>| CapturedRecord {
        start,
        end: start + line.len() as u64 + 1,
        line,
    };
    let prompt = record(
        0,
        serde_json::to_vec(
            &json!({"type":"user","uuid":id,"sessionId":"s1","message":{"content":"prompt"}}),
        )
        .unwrap(),
    );
    for offset in [prompt.end + 1, prompt.end + 3] {
        let mut reader = UnitDeriver::new(harness.channel_id, ShadowProvider::Claude);
        reader.derive(&prompt);
        reader.derive(&record(prompt.end, b" ".to_vec()));
        let result = reader.derive(&record(offset, serde_json::to_vec(&refusal).unwrap()));
        assert!(!result.iter().any(|item| matches!(item, Derived::Piece(_))));
    }
}

#[cfg(unix)]
#[test]
fn classifier_refusal_of_a_prompt_without_turn_end_still_stops_the_turn() {
    use crate::services::provider::ProviderKind;
    use crate::services::session_backend::{StreamLineState, process_claude_transcript_line};
    use crate::services::tui_o::shadow::{CapturedRecord, SourceBinding};
    use crate::services::tui_o::writer::input_facts::{InputFacts, TurnState, native::Projection};
    use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};
    use crate::services::tui_turn_state::jsonl_completion_scan_idle;
    use serde_json::json;
    let prompt = |id: &str| json!({"type":"user","uuid":id,"sessionId":"s1","message":{"role":"user","content":id}});
    let mut failures = Vec::new();
    for (label, first, target) in [
        ("task", notification(TASK, TEXT), "p2"),
        ("prompt", prompt("p1"), "p2"),
        (
            "assistant",
            json!({"type":"assistant","uuid":"a1","sessionId":"s1","message":{"role":"assistant","content":"answer"}}),
            "p2",
        ),
        ("previous prompt", prompt("p1"), "p1"),
    ] {
        let rows = [first, prompt("p2"), refusal("stop", target)];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        std::fs::File::create(&path).unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut state = StreamLineState::new();
        let mut reader = UnitDeriver::new(1, ShadowProvider::Claude);
        let (mut start, mut posted) = (0, false);
        for row in &rows {
            let line = row.to_string();
            append(&path, format!("{line}\n").as_bytes());
            assert!(process_claude_transcript_line(&line, &tx, &mut state));
            let end = start + line.len() as u64 + 1;
            posted = reader
                .derive(&CapturedRecord {
                    start,
                    end,
                    line: line.into_bytes(),
                })
                .iter()
                .any(|item| matches!(item, Derived::Piece(_)));
            start = end;
        }
        let binding = SourceBinding {
            channel_id: 1,
            provider: ShadowProvider::Claude,
            source: source_id_for("s1", &path).unwrap(),
        };
        let mut facts = InputFacts::open(binding.clone()).unwrap();
        let outcome = facts.poll(MAX_READ_BYTES).unwrap().state;
        let hash = hex::encode(Sha256::digest(std::fs::read(&path).unwrap()));
        let projection = Projection::reopen(binding, start, &hash)
            .unwrap()
            .1
            .unwrap();
        let stopped = target == "p2";
        let results = [
            posted,
            state.turn_ended,
            jsonl_completion_scan_idle(&ProviderKind::Claude, &path),
            outcome == TurnState::Idle,
            facts.last_close_aborted() == Some(true),
            projection.idle(),
        ];
        if results != [stopped; 6] {
            failures.push((label, results, outcome));
        }
    }
    assert!(
        failures.is_empty(),
        "notice, stream, scan, idle, aborted, projection: {failures:?}"
    );
}

#[cfg(unix)]
#[test]
fn classifier_herdr_bounds_exclude_background_tasks() {
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::agent_protocol::{
        NativeTerminalKind::{Aborted, Completed},
        StreamMessage,
    };
    use crate::services::claude::herdr_turn::{herdr_terminal_frame, replay_herdr_turn};
    use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
    use crate::services::provider::{CancelToken, ProviderKind};
    use serde_json::json;

    let session = "f015c358-d80b-491a-941e-07ac6c62ad91";
    let submitted = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:01Z")
        .unwrap()
        .to_utc();
    let prior = "2026-01-01T00:00:00Z";
    let id = "a7f6680e-1c83-41f1-a56f-aaa8ce886d43";
    let mut previous =
        json!({"type":"user","uuid":"earlier","message":{"role":"user","content":"earlier"}});
    let mut task = json!({"type":"user","isMeta":true,"origin":{"kind":"task-notification"},"uuid":id,
        "message":{"role":"user","content":"<task-notification><task-id>task-42</task-id><status>completed</status></task-notification>"}});
    let mut refusal = json!({"type":"system","subtype":"model_refusal_no_fallback","refusedUserMessageUuid":id,"uuid":"task-stop"});
    previous["timestamp"] = prior.into();
    for row in [&mut task, &mut refusal] {
        row["timestamp"] = submitted.to_rfc3339().into();
    }
    for row in [&mut previous, &mut task, &mut refusal] {
        row["sessionId"] = session.into();
    }
    let closed = json!({"type":"system","subtype":"turn_duration","durationMs":1,
        "sessionId":session,"timestamp":prior});
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{session}.jsonl"));
    let prefix = format!("{previous}\n{closed}\n");
    std::fs::write(&path, &prefix).unwrap();
    let token = Arc::new(CancelToken::new());
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "fixture-hash".into(),
        channel_id: "1".into(),
        logical_key: "classifier-herdr-fixture".into(),
        owner_node: "fixture".into(),
        runtime_root: dir.path().to_string_lossy().into_owned(),
    };
    let state = token.prepare_herdr_interrupt(ProviderKind::Claude, &owner);
    let saved = HerdrTurnStart::at_end_of("classifier-fixture-execution", &path, Some(submitted));
    let start = saved.offset;
    assert!(state.record_turn_start(saved));
    append(&path, format!("{task}\n{refusal}\n").as_bytes());
    let mut file = std::fs::File::open(&path).unwrap();
    let end = file.metadata().unwrap().len();
    let live = || herdr_terminal_frame(path.to_str().unwrap(), start, &owner.logical_key, &token);
    let background = live();
    let background_replay = replay_herdr_turn(&mut file, submitted, end);
    assert_eq!(replay_herdr_turn(&mut file, submitted, end - 1), None);
    let project = || {
        use crate::services::tui_o::shadow::SourceBinding;
        use crate::services::tui_o::writer::input_facts::native::Projection;
        let binding = SourceBinding {
            channel_id: 1,
            provider: ShadowProvider::Claude,
            source: source_id_for(session, &path).unwrap(),
        };
        let bytes = std::fs::read(&path).unwrap();
        Projection::reopen(
            binding,
            bytes.len() as u64,
            &hex::encode(Sha256::digest(&bytes)),
        )
        .unwrap()
        .1
        .unwrap()
    };
    let classified = project();
    assert!(classified.idle());
    assert!(!classified.idle_for_settlement());
    append(&path, format!("{closed}\n").as_bytes());
    assert!(project().idle_for_settlement());

    let human = json!({"type":"user","uuid":"human","sessionId":session,"timestamp":submitted,
        "message":{"role":"user","content":"리팩터링 진행해줘"}});
    let done = json!({"type":"result","result":"answer","sessionId":session,"timestamp":submitted});
    let mut duration = closed.clone();
    duration["timestamp"] = submitted.to_rfc3339().into();
    let body = format!("{prefix}{task}\n{duration}\n{human}\n{done}\n");
    std::fs::write(&path, &body).unwrap();
    let completed = live();
    let complete_replay = replay_herdr_turn(&mut file, submitted, body.len() as u64);
    assert!(
        background.is_none() && background_replay.is_none(),
        "{background:?} {background_replay:?}"
    );
    assert!(
        matches!(completed,Some(StreamMessage::ClaudeTuiTerminalDone { kind:Completed,ref result,.. }) if result=="answer"),
        "{completed:?}"
    );
    assert_eq!(complete_replay, Some((start, Completed, body.len() as u64)));
    let mut denied = refusal.clone();
    denied["refusedUserMessageUuid"] = "human".into();
    let body = format!("{prefix}{human}\n{denied}\n");
    std::fs::write(&path, &body).unwrap();
    assert!(matches!(
        live(),
        Some(StreamMessage::ClaudeTuiTerminalDone { kind: Aborted, .. })
    ));
    assert_eq!(
        replay_herdr_turn(&mut file, submitted, body.len() as u64),
        Some((start, Aborted, body.len() as u64))
    );

    let different_session = "8a5f6015-2ead-4a10-bb15-59593ca3a949";
    denied["sessionId"] = different_session.into();
    let rewritten = format!("{prefix}{human}\n{denied}\n");
    std::fs::write(&path, &rewritten).unwrap();
    assert_eq!(
        replay_herdr_turn(&mut file, submitted, rewritten.len() as u64),
        None
    );
    for prefix in [format!("{previous}\n"), format!("{prefix}not-json\n")] {
        let body = format!("{prefix}{task}\n{refusal}\n");
        std::fs::write(&path, &body).unwrap();
        assert_eq!(
            replay_herdr_turn(&mut file, submitted, body.len() as u64),
            None
        );
    }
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
