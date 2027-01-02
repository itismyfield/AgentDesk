use super::Plan;
use crate::services::agy_acp::relay::{
    Prefix, Record,
    launch::recorded_fixture::{Observation, TestRelay, snapshot},
    output,
};
use crate::services::tui_o::ownership::OwnershipGate;
use std::num::NonZeroU64;
use uuid::Uuid;

#[cfg(unix)]
#[tokio::test]
async fn inline_media_recorded_recovery_replays_one_foreground_input() {
    for mode in ["recover", "repeat", "output", "tool", "usage"] {
        recorded_budget(mode).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn inline_media_recorded_trajectory_stop_replays_without_profile() {
    recorded_budget("trajectory").await;
}

#[cfg(unix)]
#[tokio::test]
async fn inline_media_recorded_planner_progress_prevents_duplicate_delivery() {
    recorded_budget("reached").await;
}

#[cfg(unix)]
#[tokio::test]
async fn inline_media_model_refusal_leaves_a_resumable_fresh_session() {
    for mode in ["config", "unavailable"] {
        recorded_budget(mode).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn first_turn_error_step_names_the_limit_and_its_kst_reset() {
    recorded_budget("quota").await;
}

#[cfg(unix)]
#[tokio::test]
async fn restarted_delivery_names_this_turns_limit_and_its_kst_reset() {
    recorded_budget("quota-restart").await;
}

#[cfg(unix)]
#[tokio::test]
async fn restarted_delivery_omits_the_previous_turns_limit() {
    recorded_budget("quota-stale").await;
}

fn limit_notice(relay: &TestRelay) -> String {
    let prompt = snapshot(relay, relay.key);
    let reset = prompt.terminal_at.unwrap() + chrono::Duration::seconds(523_000);
    reset
        .with_timezone(&chrono_tz::Asia::Seoul)
        .format("재설정 시각은 %Y-%m-%d %H:%M:%S KST이에요.")
        .to_string()
}

async fn recorded_budget(mode: &str) {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let program = root.path().join("agy");
    std::fs::write(&program, r#"#!/usr/bin/env python3
import json, os, pathlib, sqlite3, sys
sys.stdout.reconfigure(line_buffering=True)
mode = os.environ["MODE"]
folder = pathlib.Path.home() / ".gemini/antigravity-acp/conversations"
folder.mkdir(parents=True, exist_ok=True)
session = "7c9e6679-7425-40de-944b-e07fc1f90ae7"
for line in sys.stdin:
    frame = json.loads(line)
    method = frame["method"]
    response = dict(jsonrpc="2.0", id=frame["id"])
    if method == "initialize":
        result = dict(protocolVersion=1, agentCapabilities=dict(sessionCapabilities=dict(resume={})))
    elif method == "session/resume":
        assert frame["params"]["sessionId"] == session
        result = dict(configOptions=[dict(id="model", type="select", currentValue="flash", options=[dict(value="flash")])])
    elif method == "session/set_config_option":
        print(json.dumps(dict(**response, error=dict(code=-32602, message="config refused"))))
        continue
    elif method == "session/new":
        session = "7c9e6679-7425-40de-944b-e07fc1f90ae8"
        models = [dict(value="default")] if mode == "unavailable" else [dict(value="default"), dict(value="flash")]
        result = dict(sessionId=session, configOptions=[dict(id="model", type="select",
            currentValue="default", options=models)])
    else:
        assert method == "session/prompt" and frame["params"]["sessionId"] == session
        assert frame["params"]["prompt"][0]["text"] == "original"
        progress = dict(
            output=dict(sessionUpdate="agent_message_chunk", content=dict(type="text", text="partial")),
            tool=dict(sessionUpdate="tool_call_update", toolCallId="exec", kind="execute", status="in_progress"),
            usage=dict(sessionUpdate="usage_update", used=1, size=2),
        ).get(mode)
        if progress:
            print(json.dumps(dict(jsonrpc="2.0", method="session/update", params=dict(sessionId=session, update=progress))))
        if session.endswith("7") and mode in ("trajectory", "reached"):
            with sqlite3.connect(folder / (session + ".db")) as db:
                db.execute("CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)")
                db.execute("INSERT INTO steps VALUES (0, ?, ?)", (17 if mode == "trajectory" else 15,
                    b"exceeds remaining inline media budget" if mode == "trajectory" else b"planner"))
            if mode == "trajectory":
                print(json.dumps(dict(**response, result=dict(stopReason="end_turn"))))
                continue
        if session.endswith("7") or mode == "repeat":
            print(json.dumps(dict(**response, error=dict(code=-32000, message="request inline media budget exceeded"))))
            continue
        if mode.startswith("quota") and not (folder / (session + ".db")).exists():
            with sqlite3.connect(folder / (session + ".db")) as db:
                db.execute("CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)")
                db.execute("INSERT INTO steps VALUES (0, 17, ?)",
                    (b"RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 145h16m40s",))
        if mode == "safety":
            with sqlite3.connect(folder / (session + ".db")) as db:
                db.execute("CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)")
                db.execute("INSERT INTO steps VALUES (0, 17, ?)",
                    (b"A response attempt was blocked by content safety filters",))
            print(json.dumps(dict(**response, result=dict(stopReason="end_turn"))))
            continue
        print(json.dumps(dict(jsonrpc="2.0", method="session/update", params=dict(sessionId=session,
            update=dict(sessionUpdate="tool_call", toolCallId="exec", kind="execute", title="ls", status="completed")
                if mode == "quota-tool" else
                dict(sessionUpdate="agent_message_chunk", content=dict(type="text", text="answer"))))))
        result = dict(stopReason="end_turn")
    print(json.dumps(dict(**response, result=result)))
"#).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut relay = TestRelay::start(
        root.path(),
        &crate::services::agy_acp::Launch {
            program,
            resolution: None,
            args: crate::services::agy_acp::ACP_ARGS
                .map(str::to_owned)
                .to_vec(),
            cwd: root.path().into(),
            env: vec![
                ("HOME".into(), root.path().to_str().unwrap().into()),
                ("MODE".into(), mode.into()),
            ],
            unset_env: vec!["GEMINI_HOME".into(), "GEMINI_CLI_HOME".into()],
        },
    );
    let answered = matches!(mode, "recover" | "trajectory" | "quota");
    let gate = OwnershipGate::default();
    let progressed = matches!(mode, "output" | "tool" | "usage" | "reached");
    let mut request = relay.request(None);
    let quota = mode.starts_with("quota");
    request.resume = (!quota && mode != "safety").then_some("7c9e6679-7425-40de-944b-e07fc1f90ae7");
    if matches!(mode, "config" | "unavailable") {
        use crate::services::agy_acp::relay::launch::{PromptFailure, prompt_recorded};
        let epoch = gate.acquired();
        let mut seen = Observation {
            recover: true,
            ..Default::default()
        };
        request.model = Some("flash");
        let failure = prompt_recorded(&relay.launch, request, (&gate, epoch), &mut seen).await;
        let expected = if mode == "config" {
            "config refused"
        } else {
            "'flash' is unavailable"
        };
        assert!(
            matches!(&failure, Err(PromptFailure::Held(why)) if why.contains(expected)),
            "{failure:?}"
        );
        relay.reattach();
        let saved = seen.bound.clone().unwrap();
        let mut next = relay.request(None);
        next.key.id = NonZeroU64::new(20).unwrap();
        next.key.nonce = Uuid::new_v4();
        next.resume = Some(&saved);
        next.model = Some("default");
        prompt_recorded(&relay.launch, next, (&gate, epoch), &mut seen)
            .await
            .unwrap();
        assert_eq!(seen.terminal.as_deref(), Some("answer"));
        return;
    }
    if matches!(mode, "quota-restart" | "quota-stale") {
        use crate::services::chat::agy_delivery::recovery_tests::restarted_footer;
        let mut seen = Observation::default();
        let limited = restarted_footer(root.path(), &relay.launch, request, &mut seen).await;
        let notice = limit_notice(&relay);
        assert!(limited.contains(&notice), "{notice}: {limited}");
        if mode == "quota-restart" {
            return;
        }
        relay.reattach();
        relay.key.id = NonZeroU64::new(20).unwrap();
        relay.key.nonce = Uuid::new_v4();
        let saved = seen.bound.clone();
        let mut next = relay.request(None);
        next.resume = saved.as_deref();
        let clean = restarted_footer(root.path(), &relay.launch, next, &mut seen).await;
        assert!(!clean.contains("오류"), "{clean}");
        return;
    }
    let dir = relay.launch.dir();
    let header = relay.launch.header();
    crate::services::chat::agy_delivery::recovery_tests::check_recovered_delivery(
        root.path(),
        &relay.launch,
        request,
        &gate,
        answered,
    )
    .await;
    if quota || mode == "safety" {
        let channel = relay.key.destination.get();
        let states =
            crate::services::tui_o::store::agy_delivery::survey(root.path(), channel).unwrap();
        let footer = Plan::restore(&states[0]).unwrap().footer.payload;
        assert!(footer.starts_with("-# 답변 실행 실패"), "{footer}");
        let notice = if quota {
            limit_notice(&relay)
        } else {
            "\n안전 검토로 답변이 멈췄어요. 요청 내용을 고쳐서 다시 보내 주세요.".to_owned()
        };
        assert!(footer.contains(&notice), "{notice}: {footer}");
        assert!(!footer.contains("clear"), "{footer}");
        assert!(!footer.contains("다시 시도"), "{footer}");
        let sealed = serde_json::to_value(&states[0]).unwrap();
        let body = sealed["recorded"]["terminal"]["Done"]["body"].as_str();
        assert_eq!(body, answered.then_some("answer"));
        return;
    }
    if mode == "trajectory" {
        std::fs::rename(root.path().join(".gemini"), root.path().join("offline")).unwrap();
    }
    let replay = output::recorded_prompt(dir, header, relay.key)
        .unwrap()
        .unwrap();
    if answered {
        assert_eq!(replay.output.body, "answer");
    } else {
        assert!(matches!(
            replay.terminal,
            Some((_, output::RecordedTerminal::Refused))
        ));
    }
    assert_eq!(
        replay.conversation.to_string(),
        if progressed {
            "7c9e6679-7425-40de-944b-e07fc1f90ae7"
        } else {
            "7c9e6679-7425-40de-944b-e07fc1f90ae8"
        }
    );
    assert_eq!(
        relay.accepted("session/prompt"),
        if progressed { 1 } else { 2 }
    );
    let mut prefix = Prefix::open(dir, header).unwrap();
    let end = prefix.durable_end().unwrap();
    let mut inputs = 0;
    while let Some(entry) = prefix.next_until(end).unwrap() {
        if matches!(entry.record, Record::Intent { body, .. } if body["kind"] == "foreground_prompt")
        {
            inputs += 1;
        }
    }
    assert_eq!(inputs, 1);
}
