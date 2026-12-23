use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::process::Command;
#[cfg(test)]
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

#[cfg(test)]
use super::actor::{self, Event};
#[cfg(test)]
use super::actor::{Handle, TurnRequest};
#[cfg(test)]
use super::rpc::Inbound;
#[cfg(test)]
use super::*;
use crate::services::process::ProcessGroupProbe;
#[cfg(test)]
use crate::services::process::{ProcessIdentity, process_group_probe};
#[cfg(test)]
use crate::services::provider::CancelToken;
#[cfg(test)]
use crate::services::stream_json_cli::codec::{AgyCodec, StreamJsonCodec};
use crate::test_support::wait::WAIT_CAP;
#[cfg(test)]
use crate::test_support::wait::{join_within, recv_within};

#[cfg(test)]
const QUICK_CANCEL: Duration = Duration::from_millis(300);

pub use super::fake_agent::{acp_turn, assert_refusal_account_quota_outcome, fake_launch};

#[test]
fn acp_model_selection_precedes_prompt() {
    use super::fake_agent::acp_turn_with_model;
    use crate::test_support::wait::{WAIT_CAP, join_within};
    use serde_json::{Value, json};

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let model = "gemini-3.8-flash-high";
    let destination = rand::random();
    let turn = acp_turn_with_model(destination, dir, "model", None, Some(model));
    // The permission round trip drains requests written before the model response.
    let ready = dir.join("model.log.ready");
    assert!(eventually(WAIT_CAP, || {
        ready.exists() || log(dir, "model").contains("session/prompt")
    }));
    let before = log(dir, "model");
    assert_eq!(before.matches("session/prompt").count(), 0, "{before}");
    assert!(ready.exists(), "{before}");
    let selection = before
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|line| line["method"] == "session/set_config_option")
        .unwrap();
    assert_eq!(
        selection["params"],
        json!({"sessionId":"sess-1","configId":"model","value":model})
    );

    std::fs::write(dir.join("model.log.approve"), []).unwrap();
    let (result, messages) = join_within(turn, WAIT_CAP);
    assert_eq!(result, Ok(()), "{messages:?}");
    let after = log(dir, "model");
    assert_eq!(after.matches("session/prompt").count(), 1, "{after}");
    assert!(
        after
            .split_once("model-approved")
            .unwrap()
            .1
            .contains("session/prompt")
    );
    actor_for(destination).send(actor::Event::Shutdown);

    let tmp = tempfile::tempdir().unwrap();
    let destination = rand::random();
    let turn = acp_turn_with_model(
        destination,
        tmp.path(),
        "model",
        None,
        Some("missing-model"),
    );
    let (result, messages) = join_within(turn, WAIT_CAP);
    assert!(
        result
            .unwrap_err()
            .contains("model 'missing-model' is unavailable")
    );
    assert!(messages.is_empty(), "{messages:?}");
    let transcript = log(tmp.path(), "model");
    assert!(transcript.contains("session/new"), "{transcript}");
    assert_eq!(
        transcript.matches("session/prompt").count(),
        0,
        "{transcript}"
    );
    actor_for(destination).send(actor::Event::Shutdown);
}

#[test]
fn a_model_reply_that_did_not_apply_the_model_sends_no_prompt() {
    use super::fake_agent::acp_turn_with_model;

    // `model_lite` reports `flash` for a `flash-lite` write: a listed family is no prefix match.
    let cases = [
        ("model_keep", "gemini-3.8-flash"),
        ("model_empty", "gemini-3.8-flash"),
        ("model_lite", "gemini-3.8-flash-lite"),
    ];
    for (mode, model) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let destination = rand::random();
        let turn = acp_turn_with_model(destination, tmp.path(), mode, None, Some(model));
        let (result, messages) = join_within(turn, WAIT_CAP);
        let error = result.unwrap_err();
        assert!(error.contains("did not apply"), "{mode}: {error}");
        assert!(messages.is_empty(), "{mode}: {messages:?}");
        let transcript = log(tmp.path(), mode);
        assert!(
            transcript.contains("session/set_config_option"),
            "{mode}: {transcript}"
        );
        assert!(
            !transcript.contains("session/prompt"),
            "{mode}: {transcript}"
        );
        actor_for(destination).send(actor::Event::Shutdown);
    }
}

#[test]
fn a_refused_model_keeps_the_resident_session_for_the_next_turn() {
    use super::fake_agent::acp_turn_with_model;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let destination = rand::random();
    let first = acp_turn_with_model(destination, dir, "model", None, None);
    assert_eq!(join_within(first, WAIT_CAP).0, Ok(()));
    let pid = pid_file(dir, "model.log.pid");

    let refused = acp_turn_with_model(destination, dir, "model", None, Some("missing-model"));
    let error = join_within(refused, WAIT_CAP).0.unwrap_err();
    assert!(error.contains("'missing-model' is unavailable"), "{error}");

    std::fs::write(dir.join("model.log.approve"), []).unwrap();
    let next = acp_turn_with_model(destination, dir, "model", None, Some("gemini-3.8-flash"));
    let (result, messages) = join_within(next, WAIT_CAP);
    assert_eq!(result, Ok(()), "{messages:?}");
    let transcript = log(dir, "model");
    assert_eq!(
        transcript.matches("\"method\":\"initialize\"").count(),
        1,
        "{transcript}"
    );
    assert_eq!(transcript.matches("session/new").count(), 1, "{transcript}");
    assert_eq!(
        transcript.matches("session/prompt").count(),
        2,
        "{transcript}"
    );
    assert!(alive(pid));
    actor_for(destination).send(actor::Event::Shutdown);
}

#[test]
fn a_broken_model_reply_leaves_no_cached_model_for_the_next_turn() {
    use super::fake_agent::acp_turn_with_model;

    for (mode, error) in [
        ("model_empty", "did not apply"),
        ("model_missing", "no configOptions"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let destination = rand::random();
        let broken = acp_turn_with_model(destination, dir, mode, None, Some("gemini-3.8-pro"));
        let refused = join_within(broken, WAIT_CAP).0.unwrap_err();
        assert!(refused.contains(error), "{mode}: {refused}");

        std::fs::write(dir.join(format!("{mode}.log.approve")), []).unwrap();
        let next = acp_turn_with_model(destination, dir, mode, None, Some("gemini-3.8-flash"));
        let (result, messages) = join_within(next, WAIT_CAP);
        assert_eq!(result, Ok(()), "{mode}: {messages:?}");
        // After the broken reply the prompt waits for a fresh session or a new write.
        let transcript = log(dir, mode);
        let (_, after) = transcript.split_once("session/set_config_option").unwrap();
        let (before_prompt, _) = after.split_once("session/prompt").unwrap();
        assert!(
            before_prompt.contains("session/new"),
            "{mode}: {transcript}"
        );
        assert_eq!(
            transcript.matches("session/prompt").count(),
            1,
            "{mode}: {transcript}"
        );
        actor_for(destination).send(actor::Event::Shutdown);
    }
}

#[test]
fn an_earlier_childs_model_reply_never_answers_the_next_childs_write() {
    use super::actor::TurnEvent;
    use super::rpc::RpcError;

    let handle = actor::spawn(None, QUICK_CANCEL);
    let start = |turn: u64, dir: &Path| {
        let (events, rx) = channel();
        let request = TurnRequest {
            turn,
            launch: fake_launch(dir, "model"),
            text: "hi".into(),
            model: Some("gemini-3.8-flash".into()),
            system: None,
            uuid_session: false,
            events,
        };
        assert!(handle.send(Event::Turn(Box::new(request))));
        rx
    };
    let finished = |rx: &std::sync::mpsc::Receiver<TurnEvent>| loop {
        match recv_within(rx, WAIT_CAP) {
            TurnEvent::Finished(result) => return result,
            _ => continue,
        }
    };

    // The first child's write (id 3: initialize, session/new, set_config_option) is cancelled.
    let first = tempfile::tempdir().unwrap();
    let rx = start(1, first.path());
    let ready = first.path().join("model.log.ready");
    assert!(eventually(WAIT_CAP, || ready.exists()));
    assert!(handle.send(Event::Cancel { turn: 1 }));
    assert_eq!(finished(&rx), Err(actor::Failure::Cancelled));

    // The next child numbers its write 3 too; the first child's late error must not end it.
    let second = tempfile::tempdir().unwrap();
    let rx = start(2, second.path());
    let ready = second.path().join("model.log.ready");
    assert!(eventually(WAIT_CAP, || ready.exists()));
    let stale = Event::Line {
        incarnation: 1,
        inbound: Inbound::Response {
            id: 3,
            outcome: Err(RpcError {
                code: -32000,
                message: "stale".into(),
                data: serde_json::Value::Null,
                exact: true,
            }),
        },
    };
    assert!(handle.send(stale));
    std::fs::write(second.path().join("model.log.approve"), []).unwrap();
    assert_eq!(finished(&rx), Ok(super::wire::StopReason::EndTurn));
    let transcript = log(second.path(), "model");
    assert_eq!(
        transcript.matches("session/prompt").count(),
        1,
        "{transcript}"
    );
    assert!(handle.send(Event::Shutdown));
}

pub fn log(dir: &Path, mode: &str) -> String {
    std::fs::read_to_string(dir.join(format!("{mode}.log"))).unwrap_or_default()
}

pub fn pid_file(dir: &Path, name: &str) -> u32 {
    let path = dir.join(name);
    let written = || std::fs::read_to_string(&path).is_ok_and(|pid| pid.ends_with('\n'));
    assert!(eventually(WAIT_CAP, written));
    std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

pub fn eventually(cap: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + cap;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

pub fn alive(pid: u32) -> bool {
    crate::services::process::unix_process_presence(pid) == ProcessGroupProbe::Live
}

#[cfg(test)]
fn run(
    handle: &Handle,
    launch: Launch,
    shared: Option<&str>,
    system: Option<&str>,
    cancel: Option<&CancelToken>,
) -> (Result<(), String>, Vec<String>) {
    let (sender, rx) = channel();
    let (events, _) = channel();
    let request = TurnRequest {
        turn: rand::random(),
        launch,
        text: "hi".into(),
        model: None,
        system: system.map(str::to_owned),
        uuid_session: false,
        events,
    };
    let outputs = turn::Outputs {
        sender,
        spool: None,
        shared_session: shared.map(str::to_owned),
        cancel,
        conversation: None,
    };
    let result = turn::drive(handle, request, outputs);
    (
        result,
        rx.try_iter()
            .map(|message| format!("{message:?}"))
            .collect(),
    )
}

#[cfg(test)]
fn text(content: &str) -> String {
    format!(
        "{:?}",
        StreamMessage::Text {
            content: content.into()
        }
    )
}

#[cfg(test)]
fn done(result: &str, session: Option<&str>) -> String {
    let session_id = session.map(str::to_owned);
    format!(
        "{:?}",
        StreamMessage::Done {
            result: result.into(),
            session_id
        }
    )
}

#[test]
fn fake_agent_turns_map_to_the_runner_message_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let handle = actor::spawn(None, QUICK_CANCEL);
    let short = run(&handle, fake_launch(dir, "short"), None, None, None);
    assert_eq!(short, (Ok(()), vec![text("hello"), done("hello", None)]));

    // The shared session value goes back byte for byte; ACP's own id never replaces it.
    let shared = " conv-7 ";
    let init = StreamMessage::Init {
        session_id: shared.into(),
        raw_session_id: Some(shared.into()),
    };
    let resumed = run(&handle, fake_launch(dir, "short"), Some(shared), None, None);
    assert_eq!(
        resumed.1,
        [
            format!("{init:?}"),
            text("hello"),
            done("hello", Some(shared))
        ]
    );
    assert_eq!(
        log(dir, "short").matches("\"initialize\"").count(),
        1,
        "one resident child"
    );

    for (mode, expected) in [
        ("empty", "without any response text"),
        ("eof", "exited before the turn finished"),
    ] {
        let handle = actor::spawn(None, QUICK_CANCEL);
        let (result, messages) = run(&handle, fake_launch(dir, mode), None, None, None);
        assert_eq!(result, Ok(()), "{mode}");
        assert!(
            matches!(messages.as_slice(), [error] if error.contains(expected)),
            "{mode}: {messages:?}"
        );
    }
    let v2 = run(
        &actor::spawn(None, QUICK_CANCEL),
        fake_launch(dir, "v2"),
        None,
        None,
        None,
    );
    assert!(
        v2.0.unwrap_err().contains("protocol version 2"),
        "a non-v1 agent is refused"
    );
    assert!(!log(dir, "v2").contains("session/new"));
    let auth = run(
        &actor::spawn(None, QUICK_CANCEL),
        fake_launch(dir, "auth"),
        None,
        None,
        None,
    );
    let auth = auth.0.unwrap_err();
    assert!(auth.contains("인증") && !auth.contains("https"), "{auth}");

    let perm = run(
        &actor::spawn(None, QUICK_CANCEL),
        fake_launch(dir, "perm"),
        None,
        None,
        None,
    );
    assert_eq!(perm.1, [text("hello"), done("hello", None)]);
    assert!(
        log(dir, "perm").contains(r#""optionId":"once""#),
        "allow_once is chosen"
    );
    super::fake_agent::assert_refusal_account_quota_outcome();
}

#[test]
fn a_silent_acp_child_can_answer_its_open_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let handle = actor::spawn(None, QUICK_CANCEL);
    let (running, launch) = (handle.clone(), fake_launch(dir.path(), "delayed"));
    let turn = std::thread::spawn(move || run(&running, launch, None, None, None));
    let reply = join_within(turn, WAIT_CAP);
    let pid = pid_file(dir.path(), "delayed.log.pid");
    let transcript = log(dir.path(), "delayed");
    assert_eq!(
        reply,
        (Ok(()), vec![text("hello"), done("hello", None)]),
        "child {pid}, alive: {}\n{transcript}",
        alive(pid),
    );
    assert!(alive(pid));
    assert_eq!(transcript.matches("session/prompt").count(), 1);
}

#[test]
fn system_prompt_rides_the_session_when_supported_else_the_first_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    for mode in ["append", "short"] {
        let handle = actor::spawn(None, QUICK_CANCEL);
        for _ in 0..2 {
            assert_eq!(
                run(&handle, fake_launch(dir, mode), None, Some("SYS"), None).0,
                Ok(())
            );
        }
        let log = log(dir, mode);
        let prompts: Vec<_> = log
            .lines()
            .filter(|l| l.contains("session/prompt"))
            .collect();
        let enveloped = prompts
            .iter()
            .filter(|line| line.contains("SYSTEM_LEN=3"))
            .count();
        let on_session = log
            .lines()
            .any(|l| l.contains("session/new") && l.contains("SYS"));
        assert_eq!(
            (prompts.len(), enveloped, on_session),
            (2, usize::from(mode == "short"), mode == "append")
        );
    }
}

#[test]
fn a_person_stop_asks_agy_to_cancel_and_teardown_or_silence_ends_the_child() {
    for (mode, source, asks, stopped) in [
        ("cancel", "explicit_stop", true, false),
        ("hang", "explicit_stop", true, true),
        ("hang", "session_teardown", false, true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let handle = actor::spawn(None, QUICK_CANCEL);
        let token = std::sync::Arc::new(CancelToken::new());
        let (running, launch, stop) = (handle.clone(), fake_launch(&dir, mode), token.clone());
        let turn = std::thread::spawn(move || run(&running, launch, None, None, Some(&stop)));
        assert!(eventually(WAIT_CAP, || log(&dir, mode).contains("session/prompt")));
        token.publish_cancel(source);
        assert_eq!(
            join_within(turn, Duration::from_secs(2)),
            (Ok(()), vec![]),
            "{source}: §4.1(a) a token-cancelled turn adds no terminal message"
        );
        assert_eq!(log(&dir, mode).contains("session/cancel"), asks, "{source}");
        let pid = pid_file(&dir, &format!("{mode}.log.pid"));
        let gone = eventually(Duration::from_secs(2), || !alive(pid));
        assert_eq!(gone, stopped, "{mode} {source}");
    }
}

#[test]
fn the_agy_recording_holds_an_acp_turn_and_refuses_a_non_uuid_session() {
    use crate::services::tui_o::store::agy_spool::AgyReservation;
    for (mode, kinds) in [
        ("uuid", &["open", "init", "delta", "body_part", "done"][..]),
        ("short", &["open", "failed"]),
    ] {
        let root = tempfile::tempdir().unwrap();
        let reservation = AgyReservation {
            destination: 41,
            logical_channel: 42,
            message: 43,
            nonce: uuid::Uuid::new_v4(),
            session_key: "discord:41",
            writer_generation: std::num::NonZeroU64::MIN,
            resume: None,
        };
        let mut spool = AgySpool::reserve(root.path(), reservation).unwrap();
        let (sender, _rx) = channel();
        let (events, _) = channel();
        let launch = fake_launch(root.path(), mode);
        let request = TurnRequest {
            turn: 1,
            launch,
            text: "hi".into(),
            model: None,
            system: None,
            uuid_session: true,
            events,
        };
        let outputs = turn::Outputs {
            sender,
            spool: Some(&mut spool),
            shared_session: None,
            cancel: None,
            conversation: None,
        };
        let result = turn::drive(&actor::spawn(None, QUICK_CANCEL), request, outputs);
        assert_eq!(result.is_ok(), mode == "uuid", "{result:?}");
        assert_eq!(
            log(root.path(), mode).contains("session/prompt"),
            mode == "uuid"
        );
        let written =
            std::fs::read_to_string(root.path().join("o_store/41/agy/v1/43/0000.jsonl")).unwrap();
        let recorded: Vec<String> = written
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(recorded, kinds, "{mode}");
    }
}

#[test]
fn a_reply_from_an_earlier_child_never_closes_the_current_turn() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().to_path_buf();
    let handle = actor::spawn(None, QUICK_CANCEL);
    assert_eq!(
        run(&handle, fake_launch(&dir, "eof"), None, None, None).0,
        Ok(())
    );
    let (current, at) = (handle.clone(), dir.clone());
    let turn =
        std::thread::spawn(move || run(&current, fake_launch(&at, "hang"), None, None, None));
    assert!(eventually(WAIT_CAP, || log(&dir, "hang").contains("session/prompt")));
    // Both children numbered their prompt 3; only the second child's answer belongs here.
    let reply = |incarnation, reason: &str| Event::Line {
        incarnation,
        inbound: Inbound::Response {
            id: 3,
            outcome: Ok(serde_json::json!({"stopReason": reason})),
        },
    };
    assert!(handle.send(reply(1, "end_turn")) && handle.send(reply(2, "refusal")));
    let (result, messages) = join_within(turn, WAIT_CAP);
    assert_eq!(result, Ok(()));
    assert!(
        matches!(messages.as_slice(), [error] if error.contains("refused")),
        "{messages:?}"
    );
}

#[test]
fn a_long_answer_reaches_turn_bridge_as_the_print_path_sends_it() {
    let dir = tempfile::tempdir().unwrap();
    let conversation = "0d4f6a2e-6b8c-4f57-9a43-2f0d1b6c7e11";
    let (_, acp) = run(
        &actor::spawn(None, QUICK_CANCEL),
        fake_launch(dir.path(), "long"),
        Some(conversation),
        None,
        None,
    );
    let mut codec = AgyCodec::new();
    let mut lines = vec![serde_json::json!({"event": "init", "conversation_id": conversation})];
    lines.extend((0..30).map(|i| serde_json::json!({"event": "step_update", "step_type": "agent_response", "text_delta": format!("line {i} of a long answer\n")})));
    lines.push(serde_json::json!({"event": "result", "status": "SUCCESS", "conversation_id": conversation}));
    let mut print: Vec<_> = lines
        .iter()
        .flat_map(|line| codec.push_stdout_line(&line.to_string()).unwrap())
        .collect();
    print.extend(codec.finish(Some(0), "").unwrap());
    let print: Vec<_> = print.iter().map(|message| format!("{message:?}")).collect();
    assert_eq!(acp.len(), 32);
    assert_eq!(acp, print);
}

#[test]
fn hard_stop_kills_only_that_destination_child_and_its_descendants() {
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let handles = [
        actor::spawn(None, QUICK_CANCEL),
        actor::spawn(None, QUICK_CANCEL),
    ];
    let turns: Vec<_> = (0..2)
        .map(|i| {
            let (handle, launch) = (handles[i].clone(), fake_launch(dirs[i].path(), "group"));
            let (events, finished) = channel();
            let request = TurnRequest {
                turn: i as u64 + 1,
                launch,
                text: "hi".into(),
                model: None,
                system: None,
                uuid_session: false,
                events,
            };
            assert!(handle.send(Event::Turn(Box::new(request))));
            finished
        })
        .collect();
    let pids = |i: usize| {
        (
            pid_file(dirs[i].path(), "group.log.pid"),
            pid_file(dirs[i].path(), "group.log.grandchild"),
        )
    };
    let (stopped, kept) = (pids(0), pids(1));
    assert!(handles[0].send(Event::Terminate { turn: 1 }));
    let finished = std::iter::repeat_with(|| recv_within(&turns[0], WAIT_CAP))
        .find(|event| matches!(event, actor::TurnEvent::Finished(_)));
    let cancelled = actor::TurnEvent::Finished(Err(actor::Failure::Cancelled));
    assert_eq!(finished, Some(cancelled));
    assert!(eventually(WAIT_CAP, || !alive(stopped.0) && !alive(stopped.1)));
    assert!(alive(kept.0) && alive(kept.1) && alive(std::process::id()));
    drop(handles);
    assert!(eventually(WAIT_CAP, || !alive(kept.0) && !alive(kept.1)));
}

#[test]
fn a_forced_stop_that_agys_answer_outran_still_ends_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().to_path_buf();
    let handle = actor::spawn(None, WAIT_CAP);
    let token = std::sync::Arc::new(CancelToken::new());
    let (stopper, at, actor) = (token.clone(), dir.clone(), handle.clone());
    let answer = std::thread::spawn(move || {
        assert!(eventually(WAIT_CAP, || log(&at, "hang").contains("session/prompt")));
        stopper.publish_cancel("explicit_stop");
        assert!(eventually(WAIT_CAP, || log(&at, "hang").contains("session/cancel")));
        // The forced stop is recorded, then agy's cancelled answer reaches the actor first.
        stopper.intend_termination(None);
        let outcome = Ok(serde_json::json!({"stopReason": "cancelled"}));
        let inbound = Inbound::Response { id: 3, outcome };
        assert!(actor.send(Event::Line {
            incarnation: 1,
            inbound
        }));
    });
    let turn = run(&handle, fake_launch(&dir, "hang"), None, None, Some(&token));
    join_within(answer, WAIT_CAP);
    assert_eq!(turn, (Ok(()), vec![]));
    let child = pid_file(&dir, "hang.log.pid");
    assert!(
        eventually(WAIT_CAP, || !alive(child)),
        "the forced stop ends the child"
    );
}

#[test]
fn an_earlier_child_exit_never_removes_the_next_child_record() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().to_path_buf();
    let handle = actor::spawn(Some(dir.clone()), QUICK_CANCEL);
    let token = std::sync::Arc::new(CancelToken::new());
    let (stopper, at) = (token.clone(), dir.clone());
    let canceller = std::thread::spawn(move || {
        assert!(eventually(WAIT_CAP, || log(&at, "deaf").contains("session/prompt")));
        stopper.publish_cancel("session_teardown");
    });
    assert_eq!(
        run(&handle, fake_launch(&dir, "deaf"), None, None, Some(&token)).0,
        Ok(())
    );
    join_within(canceller, WAIT_CAP);
    // A child deaf to stdin EOF is reaped by the forced stop; the next child spawns before
    // that waiter reports.
    let first = pid_file(&dir, "deaf.log.pid");
    assert!(eventually(WAIT_CAP, || !alive(first)));
    assert_eq!(
        run(&handle, fake_launch(&dir, "short"), None, None, None).0,
        Ok(())
    );
    let next = pid_file(&dir, "short.log.pid");
    let recorded = || {
        let record = std::fs::read_to_string(dir.join(child_record::RECORD)).unwrap_or_default();
        record.contains(&format!("\"pid\":{next},"))
    };
    let lost = eventually(Duration::from_millis(500), || !recorded());
    assert!(!lost, "the live child keeps its record");
}

#[cfg(test)]
/// The leader, and a guard that ends its group when the test scope ends, also on a panic.
struct Orphan {
    child: std::process::Child,
    _group: Group,
}

#[cfg(test)]
impl Orphan {
    /// A process group whose leader runs `script`; the leader is reaped on its own thread.
    fn start(script: &str) -> (u32, ProcessIdentity, Self) {
        let mut command = Command::new("/bin/sh");
        crate::services::process::configure_child_process_group(&mut command);
        let child = command.args(["-c", script]).spawn().unwrap();
        let pid = child.id();
        (
            pid,
            ProcessIdentity::capture(pid),
            Self {
                child,
                _group: Group(pid),
            },
        )
    }
}

#[cfg(test)]
struct Group(u32);

#[cfg(test)]
impl Drop for Group {
    /// dash's `sh -c` keeps `sleep` as a child holding the test's output. A live group's number
    /// is never reissued, so it is still this one.
    fn drop(&mut self) {
        if process_group_probe(self.0) == ProcessGroupProbe::Live {
            crate::services::process::kill_pid_tree(self.0);
        }
    }
}

#[cfg(test)]
fn write_record(dir: &Path, pid: u32, starttime: Option<u128>, lstart: Option<u128>) -> PathBuf {
    let path = dir.join(child_record::RECORD);
    let record = serde_json::json!({"pid": pid, "pgid": pid, "starttime": starttime, "macos_lstart_hash": lstart});
    std::fs::write(&path, record.to_string()).unwrap();
    path
}

#[test]
fn boot_sweep_clears_only_the_recorded_group_and_holds_on_probe_errors() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let group_gone = |pid| {
        eventually(WAIT_CAP, || {
            process_group_probe(pid) == ProcessGroupProbe::Gone
        })
    };

    // Same leader: the live recorded group is stopped.
    let (pid, identity, mut leader) = Orphan::start("sleep 1000 & wait");
    let record = write_record(
        dir,
        pid,
        identity.persisted_starttime(),
        identity.persisted_macos_lstart_hash(),
    );
    let reaper = std::thread::spawn(move || leader.child.wait());
    assert_eq!(child::sweep_recorded(&record), Ok(()));
    assert!(group_gone(pid) && !record.exists());
    join_within(reaper, WAIT_CAP).unwrap();

    // Same PID but another start time: someone else's process; untouched, record dropped.
    let (pid, identity, mut other) = Orphan::start("sleep 1000");
    let wrong = identity.persisted_starttime().map(|t| t + 1);
    let lstart = identity.persisted_macos_lstart_hash().map(|t| t + 1);
    let record = write_record(dir, pid, wrong, lstart);
    assert_eq!(child::sweep_recorded(&record), Ok(()));
    assert!(alive(pid) && !record.exists());

    // An unverifiable live PID holds: record kept, the actor spawns nothing.
    let record = write_record(dir, pid, None, None);
    assert!(child::sweep_recorded(&record).is_err() && record.exists() && alive(pid));
    let launch = fake_launch(dir, "short");
    let held = run(
        &actor::spawn(Some(dir.into()), QUICK_CANCEL),
        launch,
        None,
        None,
        None,
    );
    assert!(held.0.unwrap_err().contains("이전 agy 정리 실패"));
    assert!(
        log(dir, "short").is_empty(),
        "no spawn while the sweep holds"
    );
    other.child.kill().unwrap();
    other.child.wait().unwrap();

    // Leader gone, a grandchild left in its group: the group is stopped, then the child spawns.
    let (pid, identity, mut leader) = Orphan::start("sleep 1000 & exit 0");
    leader.child.wait().unwrap();
    write_record(
        dir,
        pid,
        identity.persisted_starttime(),
        identity.persisted_macos_lstart_hash(),
    );
    assert_eq!(process_group_probe(pid), ProcessGroupProbe::Live);
    let (result, messages) = run(
        &actor::spawn(Some(dir.into()), QUICK_CANCEL),
        fake_launch(dir, "short"),
        None,
        None,
        None,
    );
    assert_eq!((result, messages.len()), (Ok(()), 2));
    assert!(group_gone(pid));
}

#[cfg(test)]
mod recorded_relay {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Stdio;

    use serde_json::json;
    use tokio::process::Command;
    use uuid::Uuid;

    use super::WAIT_CAP;
    use crate::services::agy_acp::relay::{
        Action, Controller, Direction, Entry, Header, LOG, Prefix, Record, Relay, SOCKET,
    };
    use crate::services::tui_o::store::fault::{self, Keep, Step};

    fn header() -> Header {
        Header::new(41, Uuid::new_v4(), "config-A".into())
    }

    fn action(cause: u64, key: &str, raw: &[u8]) -> Action {
        Action {
            key: key.into(),
            cause,
            members: vec!["input-A".into()],
            direction: Direction::Request,
            rpc_id: Some(json!(1)),
            raw: raw.into(),
        }
    }

    fn rows(dir: &Path, id: &Header, end: u64) -> Vec<Entry> {
        let mut reader = Prefix::open(dir, id).unwrap();
        let mut rows = Vec::new();
        while let Some(row) = reader.next_until(end).unwrap() {
            rows.push(row);
        }
        rows
    }

    fn start(
        dir: &Path,
        id: &Header,
        script: &str,
    ) -> tokio::task::JoinHandle<std::io::Result<()>> {
        let relay = Relay::create(dir, id.clone()).unwrap();
        let child = Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        tokio::spawn(relay.run(child))
    }

    fn acp_request(
        root: &Path,
        auth_overlay: crate::services::provider_auth_profile::ProviderAuthOverlay,
    ) -> crate::services::stream_json_cli::request::ProviderTurnRequest {
        crate::services::stream_json_cli::request::ProviderTurnRequest {
            provider: crate::services::provider::ProviderKind::Antigravity,
            prompt: "hello".into(),
            system_prompt: None,
            tool_policy: Default::default(),
            model: None,
            working_directory: root.join("tmp"),
            session: None,
            timeout: std::time::Duration::from_secs(10),
            cancel: None,
            auth_overlay,
        }
    }

    #[test]
    fn test_instance_recorded_acp_spawn_uses_declared_tmpdir() {
        use crate::config::test_instance::{self, read_json_for_test, test_support as fixture};
        use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
        use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, test_support::owner};
        use crate::services::agy_acp::{
            installed,
            plan::RecordedStdio,
            relay::launch::{RELAY_ENV, RelayLaunch, serve},
        };
        use crate::services::herdr_launch::HerdrLaunchEndpoint;
        use crate::services::provider::ProviderKind;
        use crate::services::provider_auth_profile::{ProviderAuthOverlay, resolve};
        use crate::services::session_host::ServerWitness;
        use crate::test_support::wait::await_within;
        use std::collections::BTreeMap;

        const CHILD: &str = "ADK_AGY_RECORDED_TMP_CHILD";
        const AMBIENT: [&str; 6] = [
            "SYNTHETIC_AMBIENT",
            "HERDR_ENV",
            "HERDR_PANE_ID",
            "HERDR_SESSION",
            "HERDR_PANE_RUNTIME_ID",
            RELAY_ENV,
        ];
        let name = concat!(
            module_path!(),
            "::test_instance_recorded_acp_spawn_uses_declared_tmpdir"
        )
        .split_once("::")
        .unwrap()
        .1;
        if std::env::var_os(CHILD).is_none() {
            let (_temp, root, _) = fixture::agy_fixture();
            let manifest = root.join("manifest.json");
            let mut declaration = read_json_for_test(&manifest).unwrap();
            declaration["profile"]["name"] = json!("agy-acp");
            std::fs::write(&manifest, declaration.to_string()).unwrap();
            let output = fixture::command(&root)
                .current_dir(&root)
                .args(["--exact", name, "--nocapture"])
                .env(CHILD, "1")
                .envs(AMBIENT.map(|key| (key, "fixture")))
                .output()
                .unwrap();
            fixture::assert_single_test_passed(&output, name);
            return;
        }

        test_instance::initialize().unwrap();
        let instance = test_instance::current().unwrap().unwrap();
        let root = &instance.root;
        let destination = 41;
        let old_tmp = root
            .join("agy_acp")
            .join(destination.to_string())
            .join("tmp");
        let overlay = resolve(
            ProviderKind::Antigravity,
            Some("test-antigravity"),
            None,
            &Default::default(),
        )
        .unwrap();
        let validate = |overlay: &ProviderAuthOverlay| {
            test_instance::environment::validate_overlay(
                "antigravity",
                &overlay.profile_id,
                overlay.home.as_deref(),
                &overlay.env,
            )
        };
        validate(&overlay).unwrap();
        let mut invalid = overlay.clone();
        invalid
            .env
            .insert("TMPDIR".into(), old_tmp.to_str().unwrap().into());
        let rejection = "test instance host declaration rejected";
        assert_eq!(validate(&invalid).unwrap_err(), rejection);

        let request = acp_request(root, overlay);
        let capture = root.join("runtime/agy-env");
        std::fs::write(&capture, "").unwrap();
        let provider = installed(&request, destination).unwrap();
        assert_eq!(provider.unset_env, ["NVIDIA_API_KEY"]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut relay_keys = Vec::new();
        for reject in [true, false] {
            let mut launch = provider.clone();
            launch.env.push(("HERDR_FUTURE_KEY".into(), "1".into()));
            if reject {
                launch
                    .env
                    .push(("TMPDIR".into(), old_tmp.to_str().unwrap().into()));
            }
            let plan = RecordedStdio {
                logical_channel: destination,
                endpoint: HerdrLaunchEndpoint {
                    execution_node: instance.instance_id.clone(),
                    config_key: instance.herdr.endpoint_key.clone(),
                    socket_addr: instance.herdr.socket.display().to_string(),
                    herdr_session: instance.herdr.session.clone(),
                },
                owner: HostedOwner {
                    provider: "antigravity".into(),
                    runtime_root: root.display().to_string(),
                    owner_node: instance.instance_id.clone(),
                    ..owner(&destination.to_string())
                },
                identity: SessionIdentityKind::DiscordChannel,
                execution_nonce: uuid::Uuid::new_v4(),
                witness: ServerWitness::for_test(1),
            };
            let relay = RelayLaunch::prepare(
                &root.join("ar"),
                plan,
                &launch,
                instance.herdr.endpoint_key.clone(),
                std::path::Path::new("/usr/bin/env"),
            )
            .unwrap();
            let spec = relay.dir().parent().unwrap().join("spec.json");
            let document = read_json_for_test(&spec).unwrap();
            let unset_env = document["unset_env"].as_array().unwrap();
            assert!(unset_env.contains(&json!("NVIDIA_API_KEY")));
            assert!(unset_env.contains(&json!("HERDR_SESSION")));
            if !reject {
                let output = std::process::Command::new("/bin/sh")
                    .args(["-c", relay.command()])
                    .output()
                    .unwrap();
                assert!(output.status.success());
                let env = String::from_utf8(output.stdout).unwrap();
                assert!(
                    env.lines()
                        .any(|line| line.starts_with(&format!("{RELAY_ENV}=")))
                );
                relay_keys = env
                    .lines()
                    .filter_map(|line| line.split_once('='))
                    .filter(|(key, _)| key.starts_with("HERDR_"))
                    .map(|(key, _)| key.to_owned())
                    .collect();
            }
            let result = runtime.block_on(await_within(serve(&spec), WAIT_CAP));
            if reject {
                assert_eq!(result.unwrap_err().to_string(), rejection);
                let captured = std::fs::read_to_string(&capture).unwrap();
                assert!(!captured.lines().any(|line| line == "ADK_CHILD acp"));
            } else {
                result.unwrap();
            }
            let mut prefix = Prefix::open(relay.dir(), relay.header()).unwrap();
            let end = prefix.durable_end().unwrap();
            let first = prefix.next_until(end).unwrap().unwrap().record;
            if reject {
                let Record::Intent { epoch: 0, body } = first else {
                    panic!("expected a rejected spawn to record its intent, got {first:?}");
                };
                assert_eq!(body, json!({"kind": "spawn_failed"}));
            } else {
                assert!(matches!(
                    first,
                    Record::Exit {
                        code: Some(0),
                        signal: None
                    }
                ));
            }
            assert!(matches!(
                prefix.next_until(end).unwrap().unwrap().record,
                Record::Seal
            ));
            assert!(prefix.next_until(end).unwrap().is_none());
        }

        assert!(!old_tmp.exists());
        let captured = std::fs::read_to_string(capture).unwrap();
        assert_eq!(
            captured
                .lines()
                .filter(|line| *line == "ADK_CHILD acp")
                .count(),
            1
        );
        let (_, values) = captured.split_once("ADK_CHILD acp\n").unwrap();
        let values: BTreeMap<_, _> = values
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect();
        assert_eq!(
            values.get("TMPDIR").copied(),
            request.working_directory.to_str()
        );
        let login = root.parent().unwrap().parent().unwrap().join("agy-login");
        assert_eq!(values.get("HOME").copied(), login.to_str());
        let expected_path = std::env::var("PATH").unwrap();
        assert_eq!(values.get("PATH").copied(), Some(expected_path.as_str()));
        assert_eq!(values.get("AGENTDESK_TEST_AGY_LOGIN"), Some(&"1"));
        assert_eq!(values.get("AGY_CLI_DISABLE_AUTO_UPDATE"), Some(&"1"));
        let child_keys: Vec<_> = values
            .keys()
            .filter(|key| key.starts_with("HERDR_"))
            .collect();
        assert!(
            relay_keys.is_empty() && child_keys.is_empty(),
            "relay {relay_keys:?}, agy {child_keys:?}"
        );
        for key in AMBIENT
            .into_iter()
            .chain(["NVIDIA_API_KEY", "GEMINI_API_KEY"])
        {
            assert!(!values.contains_key(key), "unexpected child key: {key}");
        }
    }

    #[test]
    fn agy_installed_non_instance_keeps_channel_tmpdir() {
        use crate::config::test_instance::{requested, test_support as fixture};
        use crate::services::agy_acp::installed;
        use crate::services::provider::ProviderKind;
        use crate::services::provider_auth_profile::{ProviderAuthProfileDef, resolve};

        const CHILD: &str = "ADK_AGY_NON_INSTANCE_TMP_CHILD";
        let name = concat!(
            module_path!(),
            "::agy_installed_non_instance_keeps_channel_tmpdir"
        )
        .split_once("::")
        .unwrap()
        .1;
        if std::env::var_os(CHILD).is_none() {
            let (_temp, root, home) = fixture::agy_fixture();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .current_dir(&root)
                .env_clear()
                .env(CHILD, "1")
                .env("HOME", root.join("home"))
                .env("PATH", "/usr/bin:/bin")
                .env("AGENTDESK_ROOT_DIR", &root)
                .env("AGENTDESK_AGY_PATH", home.join("agy-bin/agy"))
                .args(["--exact", name, "--nocapture"])
                .output()
                .unwrap();
            fixture::assert_single_test_passed(&output, name);
            return;
        }

        assert!(!requested());
        let root = std::path::PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
        let overlay = resolve(
            ProviderKind::Antigravity,
            Some("fixture-agy"),
            None,
            &[(
                "fixture-agy".into(),
                ProviderAuthProfileDef {
                    provider: "antigravity".into(),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        )
        .unwrap();
        let request = acp_request(&root, overlay);
        for channel in [41, 42] {
            let launch = installed(&request, channel).unwrap();
            let tmp = root.join("agy_acp").join(channel.to_string()).join("tmp");
            assert!(tmp.is_dir());
            assert_eq!(
                launch.env,
                [
                    ("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "1".to_owned()),
                    ("TMPDIR".to_owned(), tmp.display().to_string())
                ]
            );
            assert_eq!(
                launch.args,
                [
                    "acp",
                    "--dangerously-skip-permissions",
                    "--app-data-dir",
                    "antigravity-acp"
                ]
            );
            assert_eq!(launch.cwd, request.working_directory);
            assert_eq!(launch.unset_env, ["NVIDIA_API_KEY"]);
        }
    }

    #[test]
    fn claude_and_codex_launch_their_adapter_with_the_installed_cli() {
        use crate::config::TestEnvVarGuard;
        use crate::services::agy_acp::{CLAUDE_CLI, installed};
        use crate::services::claude_command::ClaudeBinary;
        use crate::services::provider::ProviderKind;
        use crate::services::provider_auth_profile::ProviderAuthOverlay;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cli = root.join("cli");
        std::fs::write(&cli, "#!/bin/sh\necho 1.0.0\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _root = TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", &root);
        let _clis = ["AGENTDESK_CLAUDE_PATH", "AGENTDESK_CODEX_PATH"]
            .map(|name| TestEnvVarGuard::set_path_after_shared_test_env_lock(name, &cli));
        CLAUDE_CLI.get_or_init(|| || ClaudeBinary::resolve().map(|(_, resolution)| resolution));
        let bin = root.join("acp-agents/node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        for (provider, entry, variable) in [
            (
                ProviderKind::Claude,
                "claude-agent-acp",
                "CLAUDE_CODE_EXECUTABLE",
            ),
            (ProviderKind::Codex, "codex-acp", "CODEX_PATH"),
        ] {
            let mut overlay = ProviderAuthOverlay::default_for(provider.clone());
            overlay.env.insert("ACCOUNT_HOME".into(), "account".into());
            overlay.unset.insert("ACCOUNT_KEY".into());
            let mut request = acp_request(&root, overlay);
            request.provider = provider;
            std::os::unix::fs::symlink(root.join(entry), bin.join(entry)).unwrap();
            let refused = installed(&request, 41).err().unwrap();
            assert!(refused.ends_with("ACP adapter not found"), "{refused}");
            std::fs::write(root.join(entry), "").unwrap();
            let launch = installed(&request, 41).unwrap();
            assert_eq!(launch.program, bin.join(entry));
            assert!(launch.args.is_empty(), "{:?}", launch.args);
            assert_eq!(
                launch.env,
                [
                    pair("ACCOUNT_HOME", "account"),
                    pair(variable, cli.to_str().unwrap())
                ]
            );
            assert_eq!(launch.unset_env, ["ACCOUNT_KEY"]);
            assert_eq!(launch.cwd, request.working_directory);
        }
    }

    #[tokio::test]
    async fn blocked_stdin_and_detach_preserve_accepted_work_across_barrier() {
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id, "while [ ! -f go ]; do sleep 0.02; done; head -c 2097153 > received; exit $?");
            let mut old = Controller::attach(&dir, &id).await.unwrap();
            let intent = json!({"source":"input-A","text":"first\nsecond", "turn":17});
            let cause = old.intent(intent.clone()).await.unwrap().start;
            let mut raw = vec![b'x'; 2 << 20];
            raw.push(b'\n');
            let sent = action(cause, "prompt/A", &raw);
            let accepted = old.accept(sent.clone()).await.unwrap();

            // An unrelated or incompatible attachment cannot revoke the current seat.
            assert!(Controller::attach(&dir, &header()).await.is_err());
            let mut incompatible = id.clone();
            incompatible.wire_version += 1;
            assert!(Controller::attach(&dir, &incompatible).await.is_err());
            old.frontier().await.unwrap();
            let mut current = Controller::attach(&dir, &id).await.unwrap();
            let frozen = rows(&dir, &id, current.barrier().end);
            assert!(matches!(&frozen.last().unwrap().record, Record::Barrier { frozen_epoch: 1, epoch: 2 }));
            assert!(frozen.iter().any(|row| matches!(&row.record, Record::Intent { body, .. } if body == &intent)));
            assert!(frozen.iter().any(|row| row.span == accepted && matches!(&row.record, Record::Accepted { action, .. } if action == &sent)));
            assert!(!frozen.iter().any(|row| matches!(row.record, Record::WriteResult { .. })));
            assert!(old.intent(json!("stale")).await.is_err());
            assert!(current.accept(sent).await.is_err());
            drop(old);
            drop(current);
            std::fs::write(dir.join("go"), []).unwrap();
            server.await.unwrap().unwrap();
            let end = std::fs::metadata(dir.join(LOG)).unwrap().len();
            assert!(rows(&dir, &id, end).iter().any(|row| matches!(row.record,
                Record::WriteResult { accepted_start, complete: true } if accepted_start == accepted.start)));
            assert_eq!(std::fs::read(dir.join("received")).unwrap(), raw);
        }).await.unwrap();
    }

    #[tokio::test]
    async fn stdout_and_exit_remain_checkable_after_controller_disconnects() {
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id, r#"read line; while [ ! -f go ]; do sleep 0.02; done; printf '\377\000\r\nlast'; exit 7"#);
            assert!(Relay::create(&dir, id.clone()).is_err());
            let mut client = Controller::attach(&dir, &id).await.unwrap();
            let source = client.intent(json!("go")).await.unwrap();
            client.accept(action(source.start, "go", b"go\n")).await.unwrap();
            drop(client);
            std::fs::write(dir.join("go"), []).unwrap();
            server.await.unwrap().unwrap();
            for (path, mode) in [(&dir, 0o700), (&dir.join(LOG), 0o600)] {
                assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, mode);
            }
            let end = std::fs::metadata(dir.join(LOG)).unwrap().len();
            let all = rows(&dir, &id, end);
            let raw: Vec<_> = all.iter().filter_map(|row| match &row.record {
                Record::Inbound { raw, .. } => Some(raw.as_slice()), _ => None,
            }).collect();
            assert_eq!(raw, [b"\xff\0\r\n".as_slice(), b"last"]);
            assert!(all.iter().any(|row| matches!(row.record, Record::Exit { code: Some(7), .. })));
            assert!(matches!(all.last().unwrap().record, Record::Seal));
            assert!(all.windows(2).all(|pair| pair[0].span.end == pair[1].span.start));
            assert!(Prefix::open(&dir, &header()).is_err());
            let log = dir.join(LOG);
            std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o640)).unwrap();
            assert!(Prefix::open(&dir, &id).is_err());
            std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o600)).unwrap();
            let original = dir.join("original");
            std::fs::rename(&log, &original).unwrap();
            std::os::unix::fs::symlink(&original, &log).unwrap();
            assert!(Prefix::open(&dir, &id).is_err());
            std::fs::remove_file(&log).unwrap();
            std::fs::rename(original, &log).unwrap();

            let bad = source.end - 1;
            let mut file = std::fs::OpenOptions::new().read(true).write(true).open(dir.join(LOG)).unwrap();
            file.seek(SeekFrom::Start(bad)).unwrap();
            let mut byte = [0];
            file.read_exact(&mut byte).unwrap();
            file.seek(SeekFrom::Start(bad)).unwrap();
            file.write_all(&[byte[0] ^ 1]).unwrap();
            let mut reader = Prefix::open(&dir, &id).unwrap();
            while reader.position() < source.start {
                reader.next_until(end).unwrap().unwrap();
            }
            assert!(reader.next_until(end).is_err());
            assert!(reader.next_until(end).is_err());
        }).await.unwrap();
    }

    #[tokio::test]
    async fn torn_accept_is_neither_public_nor_sent() {
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id, "read line && echo unexpected > received");
            assert_eq!(
                std::fs::metadata(dir.join(SOCKET))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            let mut client = Controller::attach(&dir, &id).await.unwrap();
            let source = client.intent(json!("A")).await.unwrap();
            let _fault = fault::plant(
                &dir,
                Step::Append(Keep::Half),
                std::io::ErrorKind::Other,
                Some(1),
            );
            assert!(
                client
                    .accept(action(source.start, "A", b"A\n"))
                    .await
                    .is_err()
            );
            assert!(Controller::attach(&dir, &id).await.is_err());
            let physical = std::fs::metadata(dir.join(LOG)).unwrap().len();
            assert!(physical > source.end);
            let mut reader = Prefix::open(&dir, &id).unwrap();
            while reader.next_until(source.end).unwrap().is_some() {}
            assert!(reader.next_until(physical).is_err());
            assert_eq!(reader.position(), source.end);
            assert!(!dir.join("received").exists());
            server.abort();
            let _ = server.await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn lost_ack_and_partial_old_frame_leave_one_submission_in_the_prefix() {
        use tokio::io::{AsyncWrite, AsyncWriteExt};

        async fn frame(pipe: &mut (impl AsyncWrite + Unpin), value: serde_json::Value) {
            let payload = serde_json::to_vec(&value).unwrap();
            pipe.write_u32(payload.len() as u32).await.unwrap();
            pipe.write_all(&payload).await.unwrap();
        }

        // An independent controller exits without reading its ACKs. Its last request crosses
        // the socket in two parts with a controller replacement between them.
        const PEER: &str = r#"import os, socket, sys
source = sys.stdin.buffer
def frame():
    size = source.read(4)
    return size + source.read(int.from_bytes(size, "big"))
sock = socket.socket(socket.AF_UNIX)
sock.connect("control.sock")
sock.sendall(frame())
sock.sendall(frame())
last = frame()
sock.sendall(last[:5])
open("partial", "wb").close()
source.read(1)
try:
    sock.sendall(last[5:])
except OSError:
    pass
os._exit(0)"#;

        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id,
                "while IFS= read -r line; do echo \"$line\" >> received; if [ \"$line\" = done ]; then while [ ! -f finish ]; do sleep 0.02; done; exit 0; fi; done");
            let mut first = Controller::attach(&dir, &id).await.unwrap();
            let cause = first.intent(json!("dispatch")).await.unwrap().start;
            drop(first);
            let mut lost = Command::new("python3").args(["-c", PEER]).current_dir(&dir)
                .stdin(Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let mut pipe = lost.stdin.take().unwrap();
            frame(&mut pipe, json!({"op":"attach","data":id})).await;
            frame(&mut pipe, json!({"op":"accept", "data":action(cause, "A", b"first\n")})).await;
            frame(&mut pipe, json!({"op":"accept", "data":action(cause, "B", b"stale\n")})).await;
            while !dir.join("partial").exists() || !dir.join("received").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let mut next = Controller::attach(&dir, &id).await.unwrap();
            pipe.write_all(b"!").await.unwrap();
            assert!(lost.wait().await.unwrap().success());
            let at_barrier = rows(&dir, &id, next.barrier().end);
            assert_eq!(at_barrier.iter().filter(|e| matches!(&e.record, Record::Accepted { action, .. } if action.key == "A")).count(), 1);
            next.accept(action(cause, "C", b"done\n")).await.unwrap();
            std::fs::write(dir.join("finish"), []).unwrap();
            server.await.unwrap().unwrap();
            assert_eq!(std::fs::read(dir.join("received")).unwrap(), b"first\ndone\n");
            let end = Prefix::open(&dir, &id).unwrap().durable_end().unwrap();
            assert!(!rows(&dir, &id, end).iter().any(|e| matches!(&e.record, Record::Accepted { action, .. } if action.key == "B")));
        }).await.unwrap();
    }

    #[tokio::test]
    async fn complete_stdout_bytes_without_sync_never_enter_the_frontier() {
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(
                &dir,
                &id,
                "while [ ! -f go ]; do sleep 0.02; done; echo inbound; read line",
            );
            let mut client = Controller::attach(&dir, &id).await.unwrap();
            let before = client.frontier().await.unwrap();
            let _fault = fault::plant(
                &dir,
                Step::Append(Keep::All),
                std::io::ErrorKind::Other,
                Some(1),
            );
            std::fs::write(dir.join("go"), []).unwrap();
            assert_eq!(
                server.await.unwrap().unwrap_err().kind(),
                std::io::ErrorKind::Other
            );
            let physical_end = std::fs::metadata(dir.join(LOG)).unwrap().len();
            assert!(physical_end > before);
            assert!(client.frontier().await.is_err());
            let mut prefix = Prefix::open(&dir, &id).unwrap();
            assert_eq!(prefix.durable_end().unwrap(), before);
            assert!(prefix.next_until(physical_end).is_err());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn closed_stdin_records_failed_delivery_while_the_child_is_alive() {
        tokio::time::timeout(WAIT_CAP, async {
            let tmp = tempfile::tempdir_in("/tmp").unwrap();
            let dir = tmp.path().join("episode");
            let id = header();
            let server = start(&dir, &id,
                "exec 0<&-; touch closed; while [ ! -f quit ]; do sleep 0.02; done; exit 9");
            while !dir.join("closed").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let mut client = Controller::attach(&dir, &id).await.unwrap();
            let cause = client.intent(json!("one")).await.unwrap().start;
            let accepted = client.accept(action(cause, "one", b"one\n")).await.unwrap();
            loop {
                let prefix = rows(&dir, &id, client.frontier().await.unwrap());
                assert!(!prefix.iter().any(|e| matches!(e.record, Record::Exit { .. })));
                if prefix.iter().any(|e| matches!(e.record, Record::WriteResult { accepted_start, complete: false } if accepted_start == accepted.start)) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let mut new = Controller::attach(&dir, &id).await.unwrap();
            assert!(new.accept(action(cause, "next", b"next\n")).await.is_err());
            std::fs::write(dir.join("quit"), []).unwrap();
            server.await.unwrap().unwrap();
            let end = Prefix::open(&dir, &id).unwrap().durable_end().unwrap();
            let prefix = rows(&dir, &id, end);
            assert_eq!(prefix.iter().filter(|e| matches!(e.record, Record::Accepted { .. })).count(), 1);
            assert!(prefix.iter().any(|e| matches!(e.record, Record::Exit { code: Some(9), .. })));
        }).await.unwrap();
    }
}

#[cfg(test)]
mod native_error_tests {
    use std::num::NonZeroU64;
    use std::os::unix::fs::PermissionsExt;

    use crate::services::tui_o::store::agy_spool::AgyReservation;

    use super::*;

    const AGENT: &str = r#"#!/usr/bin/env python3
import json
import pathlib
import sqlite3
import sys

assert sys.argv[1:] == ['acp', '--dangerously-skip-permissions', '--app-data-dir', 'antigravity-acp']
session = '7c9e6679-7425-40de-944b-e07fc1f90ae7'
conversations = pathlib.Path.home() / '.gemini/antigravity-acp/conversations'

def send(**fields):
    print(json.dumps(dict(jsonrpc='2.0', **fields)), flush=True)

first = True
for line in sys.stdin:
    request = json.loads(line)
    method = request['method']
    if method == 'initialize':
        result = dict(protocolVersion=1, agentCapabilities={})
    elif method == 'session/new':
        conversations.mkdir(parents=True)
        db = sqlite3.connect(conversations / (session + '.db'))
        db.execute('CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)')
        result = dict(sessionId=session)
    else:
        assert method == 'session/prompt' and request['params']['sessionId'] == session
        assert request['params']['prompt'][0]['text'] == ('first' if first else 'next')
        content = 'provider error text' if first else 'normal reply'
        if first:
            with db:
                db.execute('INSERT INTO steps VALUES (0, 17, ?)', (b'UNAVAILABLE (code 503): Upstream unavailable.',))
        first = False
        send(method='session/update', params=dict(sessionId=session, update=dict(
            sessionUpdate='agent_message_chunk', content=dict(type='text', text=content))))
        result = dict(stopReason='end_turn')
    send(id=request['id'], result=result)
"#;

    #[test]
    fn only_the_current_acp_prompt_error_step_fails_its_turn() {
        let root = tempfile::tempdir().unwrap();
        let program = root.path().join("agy");
        std::fs::write(&program, AGENT).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let launch = Launch {
            program,
            resolution: None,
            args: [
                "acp",
                "--dangerously-skip-permissions",
                "--app-data-dir",
                "antigravity-acp",
            ]
            .map(str::to_owned)
            .to_vec(),
            cwd: root.path().into(),
            env: vec![("HOME".into(), root.path().to_str().unwrap().into())],
            unset_env: vec!["GEMINI_HOME".into(), "GEMINI_CLI_HOME".into()],
        };
        let handle = actor::spawn(None, QUICK_CANCEL);
        let submit = |id, prompt: &'static str| {
            let root = root.path().to_owned();
            let launch = launch.clone();
            let handle = handle.clone();
            join_within(
                std::thread::spawn(move || {
                    let reservation = AgyReservation {
                        destination: 41,
                        logical_channel: 41,
                        message: id,
                        nonce: uuid::Uuid::new_v4(),
                        session_key: "discord:41",
                        writer_generation: NonZeroU64::MIN,
                        resume: None,
                    };
                    let mut spool = AgySpool::reserve(&root, reservation).unwrap();
                    let (sender, stream) = channel();
                    let request = TurnRequest {
                        turn: id,
                        launch,
                        text: prompt.into(),
                        model: None,
                        system: None,
                        uuid_session: true,
                        events: channel().0,
                    };
                    let outputs = turn::Outputs {
                        sender,
                        spool: Some(&mut spool),
                        shared_session: None,
                        cancel: None,
                        conversation: None,
                    };
                    assert_eq!(turn::drive(&handle, request, outputs), Ok(()));
                    let rows = std::fs::read_to_string(
                        root.join(format!("o_store/41/agy/v1/{id}/0000.jsonl")),
                    )
                    .unwrap();
                    let outcomes = rows.lines().filter_map(|line| {
                        let row: serde_json::Value = serde_json::from_str(line).unwrap();
                        let kind = row["kind"].as_str().unwrap();
                        matches!(kind, "failed" | "done").then(|| kind.to_owned())
                    });
                    (
                        stream.try_iter().collect::<Vec<_>>(),
                        outcomes.collect::<Vec<_>>(),
                    )
                }),
                WAIT_CAP,
            )
        };

        let (first, failed) = submit(1, "first");
        assert!(
            matches!(
                first.as_slice(),
                [StreamMessage::Text { content }, StreamMessage::Error { message, .. }]
                    if content == "provider error text" && message == "Upstream unavailable."
            ),
            "{first:?}"
        );
        assert_eq!(failed, ["failed"]);

        let (next, completed) = submit(2, "next");
        assert!(
            matches!(
                next.as_slice(),
                [StreamMessage::Text { content }, StreamMessage::Done { result, .. }]
                    if content == "normal reply" && result == content
            ),
            "{next:?}"
        );
        assert_eq!(completed, ["done"]);
    }
}
