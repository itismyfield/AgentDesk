use super::*;
use crate::services::claude_tui::activity::BashDurations;
use crate::services::session_backend::StreamLineState;

fn parse_lines(
    input: &str,
) -> (
    WatcherLineOutcome,
    String,
    WatcherToolState,
    StreamLineState,
) {
    let mut buffer = input.to_string();
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();
    let outcome =
        process_watcher_lines(&mut buffer, &mut state, &mut full_response, &mut tool_state);
    assert!(buffer.is_empty());
    (outcome, full_response, tool_state, state)
}

#[test]
fn native_claude_tool_parent_span_roundtrips() {
    use serde_json::json;

    let tool = |ms, id: &str, name| {
        json!({
            "type":"assistant","sessionId":"native","uuid":format!("record-{id}"),
            "timestamp":format!("2026-12-05T03:00:00.{ms:03}Z"),
            "message":{"role":"assistant","content":[
                {"type":"tool_use","id":id,"name":name,"input":{"command":"pwd"}}
            ]}
        })
    };
    let mut direct = tool(2, "one", "Bash");
    direct["parent_tool_use_id"] = json!(" task-a ");
    let mut conflicting = tool(4, "ambiguous", "Bash");
    conflicting["parentToolUseId"] = json!("task-a");
    conflicting["parentToolUseID"] = json!("task-b");
    let mut orphan = tool(5, "orphan", "Read");
    orphan["parentToolUseId"] = json!("absent");
    let mut sidechain = tool(6, "unproved", "Read");
    sidechain["isSidechain"] = json!(true);
    sidechain["message"]["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"text","text":"not the parent answer"}));
    let mut ordinary = tool(8, "top", "Bash");
    ordinary["parent_tool_use_id"] = json!(null);
    let rows = [
        tool(0, "task-a", "Agent"),
        tool(1, "task-b", "Task"),
        direct,
        json!({"type":"progress","sessionId":"native","parentToolUseID":"task-b",
            "data":{"type":"agent_progress","message":tool(3, "two", "Bash")}}),
        conflicting,
        orphan,
        sidechain,
        ordinary,
    ];
    let mut buffer: String = rows.iter().map(|row| format!("{row}\n")).collect();
    let (_, _, watcher, _) = parse_lines(&buffer);
    let mut tools = WatcherToolState::for_native_claude_run(
        Some("2026-12-05T03:00:00Z".parse().unwrap()),
        "native",
    );
    let mut response = String::new();
    process_watcher_lines_for_turn(
        &mut buffer,
        &mut StreamLineState::new(),
        &mut response,
        &mut tools,
        None,
        None,
    );
    let temp = tempfile::tempdir().unwrap();
    tools.attach_native_claude_tools(&temp.path().join("native.jsonl"));
    assert!(response.is_empty());

    let events = serde_json::to_value(&tools.transcript_events).unwrap();
    let cases = [
        ("task-a", None, 0),
        ("one", Some("task-a"), 2),
        ("task-b", None, 1),
        ("two", Some("task-b"), 3),
        ("top", None, 8),
    ];
    assert_eq!(events.as_array().unwrap().len(), cases.len());
    for (event, (span, parent, ms)) in events.as_array().unwrap().iter().zip(cases) {
        assert_eq!(event["kind"], "tool_use");
        assert_eq!(event["span_id"], span);
        assert_eq!(event["offset_ms"], ms);
        assert_eq!(
            event.get("parent_span_id").cloned(),
            parent.map(|id| json!(id))
        );
        if span == "two" {
            assert!(event.get("content").is_none());
        } else {
            assert_eq!(event["content"], r#"{"command":"pwd"}"#);
        }
    }
    assert!(
        watcher
            .transcript_events
            .iter()
            .all(|event| event.parent_span_id.is_none())
    );
    let decoded: Vec<SessionTranscriptEvent> = serde_json::from_value(events.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), events);
    let legacy = json!({"kind":"tool_use","tool_name":"Bash","is_error":false});
    let decoded: SessionTranscriptEvent = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), legacy);
}

#[test]
fn native_claude_deduplicates_proven_children_before_the_span_limit() {
    assert_native_claude_child_spans(260, false);
    assert_native_claude_child_spans(270, true);
}

fn assert_native_claude_child_spans(first_file_count: usize, inline_only: bool) {
    use serde_json::json;

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("native/subagents");
    std::fs::create_dir_all(&dir).unwrap();
    let row = |name: &str, ids: Vec<String>| {
        let blocks: Vec<_> = ids
            .into_iter()
            .map(|id| json!({"type":"tool_use","name":name,"id":id,"input":{}}))
            .collect();
        json!({"type":"assistant","sessionId":"native","timestamp":"2026-12-05T03:00:00Z",
            "message":{"role":"assistant","content":blocks}})
    };
    let ids = |prefix: &str, n: usize| (0..n).map(|i| format!("{prefix}-{i}")).collect::<Vec<_>>();
    let progress = |parent: &str, child: &str, message: serde_json::Value| {
        json!({"type":"progress","sessionId":"native","parentToolUseID":parent,
            "data":{"type":"agent_progress","agentId":child,"message":message}})
    };
    let mut outer = progress("a", "child-a", row("Read", ids("outer", 1)));
    outer["agentId"] = json!("unrelated");
    let mut nested = progress("a", "child-a", row("Read", ids("nested", 1)));
    nested["data"]["message"]["agentId"] = json!("unrelated");
    let agents = [
        ("a", "child-a"),
        ("b", "child-b"),
        ("c", "shared"),
        ("d", "shared"),
    ];
    let mut records = vec![
        row(
            "Agent",
            agents.iter().map(|(id, _)| id.to_string()).collect(),
        ),
        progress("a", "unrelated", row("Read", ids("wrong", 1))),
        outer,
        nested,
        progress("c", "shared", row("Read", ids("duplicate", 1))),
        progress("a", "child-a", row("Read", ids("conflict", 1))),
        progress("b", "child-b", row("Read", ids("conflict", 1))),
        progress("a", "child-a", row("Read", ids("child-a", 260))),
        progress("a", "child-a", row("Read", ids("child-a", 260))),
    ];
    if inline_only {
        records.push(progress("a", "child-a", row("Read", ids("inline", 1))));
    }
    for (parent, child) in agents {
        records.push(json!({"type":"user","sessionId":"native","toolUseResult":{"agentId":child},
            "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":parent,"content":"done"}]}}));
    }
    let mut expected = Vec::new();
    for (parent, child, count) in [("a", "child-a", first_file_count), ("b", "child-b", 10)] {
        let spans = ids(child, count);
        let message = row("Read", spans.clone());
        std::fs::write(
            dir.join(format!("agent-{child}.jsonl")),
            format!("{message}\n"),
        )
        .unwrap();
        expected.extend(spans.into_iter().map(|span| (span, parent.to_owned())));
    }
    let mut buffer: String = records.iter().map(|r| format!("{r}\n")).collect();
    let mut tools = WatcherToolState::for_native_claude_run(None, "native");
    process_watcher_lines(
        &mut buffer,
        &mut StreamLineState::new(),
        &mut String::new(),
        &mut tools,
    );
    tools.attach_native_claude_tools(&temp.path().join("native.jsonl"));
    let actual: Vec<_> = tools
        .transcript_events
        .into_iter()
        .filter_map(|e| Some((e.span_id?, e.parent_span_id?)))
        .collect();
    if inline_only {
        expected.insert(260, ("inline-0".to_string(), "a".to_string()));
    }
    assert_eq!(actual, expected);
}

fn native_claude_events(records: &[serde_json::Value]) -> Vec<SessionTranscriptEvent> {
    native_claude_events_with_durations(records, &BashDurations::default())
}

fn native_claude_events_with_durations(
    records: &[serde_json::Value],
    measured: &BashDurations,
) -> Vec<SessionTranscriptEvent> {
    let mut buffer: String = records.iter().map(|row| format!("{row}\n")).collect();
    let mut tools = WatcherToolState::for_native_claude_run(
        Some("2026-12-05T03:00:00Z".parse().unwrap()),
        "native",
    );
    process_watcher_lines(
        &mut buffer,
        &mut StreamLineState::new(),
        &mut String::new(),
        &mut tools,
    );
    let temp = tempfile::tempdir().unwrap();
    let windows = tools.attach_native_claude_tools(&temp.path().join("native.jsonl"));
    windows.apply(&mut tools.transcript_events, measured);
    tools.transcript_events
}

fn native_claude_row(kind: &str, ms: u64, block: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "type":kind,"sessionId":"native","uuid":format!("{kind}-{ms}"),
        "timestamp":format!("2026-12-05T03:00:00.{ms:03}Z"),
        "message":{"role":kind,"content":[block]}
    })
}

#[test]
fn native_claude_request_blobs_keep_tool_times_and_agent_usage() {
    use serde_json::json;

    let call = |id: &str, name| json!({"type":"tool_use","id":id,"name":name,"input":{}});
    let done = |id: &str| json!({"type":"tool_result","tool_use_id":id,"content":"done"});
    let mut agent_done = native_claude_row("user", 300, done("agent"));
    agent_done["toolUseResult"] = json!({"agentId":"child","totalDurationMs":415,"totalTokens":23});
    let blob = json!({"type":"api-request-blob","sessionId":"native","timestamp":null,
    "message":{"role":"assistant","content":[
        call("agent", "Agent"), call("before", "Bash"), call("after", "Bash"),
        done("agent"), done("before"), done("after")
    ]}});
    let events = native_claude_events(&[
        native_claude_row("assistant", 100, call("agent", "Agent")),
        native_claude_row("assistant", 110, call("before", "Bash")),
        native_claude_row("user", 260, done("before")),
        native_claude_row("assistant", 270, call("after", "Bash")),
        agent_done,
        blob.clone(),
        native_claude_row("user", 520, done("after")),
        blob,
    ]);
    let timed: Vec<_> = events
        .iter()
        .map(|event| (event.span_id.as_deref(), event.exec_ms, event.tokens))
        .collect();
    assert_eq!(
        timed,
        [
            (Some("agent"), Some(415), Some(23)),
            (Some("before"), Some(150), None),
            (Some("after"), Some(250), None),
        ]
    );
}

#[test]
fn native_claude_unmeasured_calls_keep_proven_times_and_hide_only_waits() {
    use serde_json::json;

    let call = |id: &str, name: &str| json!({"type":"tool_use","id":id,"name":name,"input":{}});
    let done = |id: &str| json!({"type":"tool_result","tool_use_id":id,"content":"done"});
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("native/subagents");
    std::fs::create_dir_all(&dir).unwrap();
    let child: String = [
        native_claude_row("assistant", 110, call("first", "Bash")),
        native_claude_row("assistant", 111, call("second", "Bash")),
        native_claude_row("user", 310, done("first")),
        native_claude_row("user", 330, done("second")),
        native_claude_row("assistant", 400, call("fetch", "WebFetch")),
        native_claude_row("assistant", 401, call("behind", "Bash")),
        native_claude_row("user", 700, done("fetch")),
        native_claude_row("user", 710, done("behind")),
        native_claude_row("assistant", 720, call("repeated", "Bash")),
        native_claude_row("assistant", 721, call("repeated", "Bash")),
        native_claude_row("user", 730, done("repeated")),
        native_claude_row("assistant", 740, call("later", "Bash")),
        native_claude_row("user", 800, done("later")),
    ]
    .iter()
    .map(|row| format!("{row}\n"))
    .collect();
    std::fs::write(dir.join("agent-child.jsonl"), child).unwrap();
    let mut agent_done = native_claude_row("user", 900, done("agent"));
    agent_done["toolUseResult"] = json!({"agentId":"child"});
    let mut buffer = format!(
        "{}\n{agent_done}\n",
        native_claude_row("assistant", 100, call("agent", "Agent"))
    );
    let mut tools = WatcherToolState::for_native_claude_run(
        Some("2026-12-05T03:00:00Z".parse().unwrap()),
        "native",
    );
    process_watcher_lines(
        &mut buffer,
        &mut StreamLineState::new(),
        &mut String::new(),
        &mut tools,
    );
    tools.attach_native_claude_tools(&temp.path().join("native.jsonl"));
    let exec = |id: &str| {
        let mut events = tools.transcript_events.iter();
        let event = events.find(|event| event.span_id.as_deref() == Some(id));
        event.unwrap().exec_ms
    };
    assert_eq!(
        ["first", "second", "fetch", "behind", "repeated", "later"].map(exec),
        [Some(200), None, Some(300), None, None, Some(60)]
    );
}

#[test]
fn native_claude_bash_exec_excludes_queued_siblings_without_serializing_parallel_calls() {
    use chrono::{DateTime, TimeDelta, Utc};
    use serde_json::{Value, json};

    let start: DateTime<Utc> = "2026-12-05T03:00:00Z".parse().unwrap();
    let mut rows = Vec::new();
    let mut add = |kind: &str, ms: i64, group: &str, id: &str| {
        let block = if kind == "assistant" {
            json!({"type":"tool_use","id":id,"name":"Bash","input":{}})
        } else {
            json!({"type":"tool_result","tool_use_id":id,"content":"done"})
        };
        let mut row = native_claude_row(kind, 0, block);
        row["timestamp"] = json!(start + TimeDelta::milliseconds(ms));
        if kind == "assistant" {
            row["message"]["id"] = json!(group);
            row["uuid"] = json!(format!("request-{id}"));
        } else {
            row["sourceToolAssistantUUID"] = json!(format!("request-{id}"));
        }
        rows.push(row);
    };
    for (kind, ms, group, id) in [
        ("assistant", 2562, "serial-a", "nine"),
        ("assistant", 2757, "serial-a", "two"),
        ("user", 12361, "", "nine"),
        ("user", 14644, "", "two"),
        ("assistant", 16000, "serial-b", "three"),
        ("assistant", 16213, "serial-b", "one"),
        ("user", 19149, "", "three"),
        ("user", 20331, "", "one"),
        ("assistant", 30000, "parallel", "long"),
        ("assistant", 30010, "parallel", "short"),
        ("user", 31200, "", "short"),
        ("user", 34200, "", "long"),
        ("assistant", 35000, "control", "control-a"),
        ("user", 35050, "", "control-a"),
        ("assistant", 35100, "control", "control-b"),
        ("user", 35200, "", "control-b"),
        ("assistant", 36000, "other-message", "uncertain-a"),
        ("user", 35999, "", "uncertain-a"),
        ("assistant", 36100, "different-message", "uncertain-b"),
        ("user", 36300, "", "uncertain-b"),
        ("user", 36400, "", "uncertain-a"),
        ("assistant", 37000, "skew-a", "clock-a"),
        ("user", 37300, "", "clock-a"),
        ("assistant", 37100, "skew-b", "clock-b"),
        ("user", 37400, "", "clock-b"),
    ] {
        add(kind, ms, group, id);
    }
    let measurement = |id: &str, ms: u64| {
        json!({"hook_event_name":"PostToolUse","tool_name":"Bash",
        "tool_use_id":id,"duration_ms":ms,"tool_input":{}, "tool_response":{}})
    };
    let mut measured = BashDurations::default();
    for (id, ms) in [
        ("short", 1100),
        ("long", 4000),
        ("two", 2000),
        ("nine", 9000),
        ("one", 1000),
        ("three", 3000),
    ] {
        measured.observe_post(&measurement(id, ms));
    }
    let expected = [
        ("nine", 2562, 9000),
        ("two", 2757, 2000),
        ("three", 16000, 3000),
        ("one", 16213, 1000),
        ("long", 30000, 4000),
        ("short", 30010, 1100),
        ("control-a", 35000, 50),
        ("control-b", 35100, 100),
    ];
    let projection = |records: &[Value], durations: &BashDurations| {
        native_claude_events_with_durations(records, durations)
            .into_iter()
            .map(|e| (e.span_id.unwrap(), e.offset_ms, e.exec_ms))
            .collect::<Vec<_>>()
    };
    for (receipts, present) in [(&measured, true), (&BashDurations::default(), false)] {
        let actual = projection(&rows, receipts);
        assert_eq!(actual.len(), expected.len() + 4);
        assert!(
            actual[expected.len()..]
                .iter()
                .all(|(_, _, ran)| ran.is_none())
        );
        for ((id, offset, ran), (want, issued, measured_ms)) in actual.iter().zip(expected) {
            assert_eq!((id.as_str(), *offset), (want, Some(issued)));
            assert_eq!(
                *ran,
                (present || want.starts_with("control-")).then_some(measured_ms),
                "{id}"
            );
        }
    }
    measured.observe_post(&measurement("two", 2001));
    let mut wrong_origin = rows[2].clone();
    wrong_origin["sourceToolAssistantUUID"] = json!("unrelated-record");
    wrong_origin["timestamp"] = json!(start);
    rows.insert(2, wrong_origin);
    let crossing = projection(&rows, &measured);
    assert_eq!((crossing[0].2, crossing[1].2), (Some(9000), None));
}

#[test]
fn native_claude_repl_inner_calls_name_their_repl_without_a_false_duration() {
    use serde_json::json;

    let call = |id: &str, name| json!({"type":"tool_use","id":id,"name":name,"input":{}});
    let done = |id: &str| json!({"type":"tool_result","tool_use_id":id,"content":"done"});
    let inner = |kind, block| {
        let mut row = native_claude_row(kind, 400, block);
        row["isVirtual"] = json!(true);
        row
    };
    let events = native_claude_events(&[
        native_claude_row("assistant", 100, call("outer", "REPL")),
        json!({"type":"data-flow-records","sessionId":"native","records":[
            {"tool_use_id":"outer","inner_call_index":0,"tool_name":"Read"}
        ]}),
        inner("assistant", call("repl_proven", "Read")),
        inner("user", done("repl_proven")),
        inner("assistant", call("repl_unrecorded", "Bash")),
        inner("user", done("repl_unrecorded")),
        native_claude_row("user", 450, done("outer")),
        native_claude_row("assistant", 500, call("instant", "Bash")),
        native_claude_row("user", 500, done("instant")),
    ]);
    let spans: Vec<_> = events
        .iter()
        .map(|event| {
            (
                event.span_id.as_deref(),
                event.parent_span_id.as_deref(),
                event.exec_ms,
            )
        })
        .collect();
    assert_eq!(
        spans,
        [
            (Some("outer"), None, Some(350)),
            (Some("repl_proven"), Some("outer"), None),
            (Some("repl_unrecorded"), None, None),
            (Some("instant"), None, Some(0)),
        ]
    );
}

#[test]
fn thinking_redaction_keeps_private_text_out_of_transcript_and_response() {
    let private = "private-thinking-8705";
    let start = serde_json::json!({
        "type": "content_block_start",
        "content_block": {"type": "thinking", "thinking": ""}
    });
    let delta = serde_json::json!({
        "type": "content_block_delta",
        "delta": {"type": "thinking_delta", "thinking": private}
    });
    let stop = serde_json::json!({"type": "content_block_stop"});
    let (_, full_response, tool_state, _) = parse_lines(&format!("{start}\n{delta}\n{stop}\n"));
    let events = &tool_state.transcript_events;
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.kind, SessionTranscriptEventKind::Thinking);
    assert_eq!(event.status.as_deref(), Some("info"));
    assert!(event.summary.is_none());
    assert!(event.content.is_empty());
    assert!(event.tool_name.is_none());
    assert!(!serde_json::to_string(events).unwrap().contains(private));
    assert!(full_response.is_empty());
}

#[test]
fn generic_auth_and_overload_error_results_remain_hard_results() {
    for diagnostic in [
        "oauth token expired while explaining an error code",
        "529 server overloaded; please try again later",
        "Error: Unknown Codex error: unauthorized",
        "Error: Unknown Qwen error: rate limit",
    ] {
        let input = serde_json::json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "result": diagnostic,
            "session_id": "sess-generic-error",
        })
        .to_string()
            + "\n";
        let (outcome, full_response, tool_state, _) = parse_lines(&input);

        assert!(outcome.found_result, "diagnostic={diagnostic}");
        assert_eq!(
            outcome.terminal_kind,
            Some(WatcherTerminalKind::HardResult),
            "diagnostic={diagnostic}"
        );
        assert_eq!(full_response, diagnostic);
        assert_eq!(tool_state.transcript_events.len(), 1);
        assert_eq!(tool_state.transcript_events[0].content, diagnostic);
    }
}

#[test]
fn bare_provider_prose_is_non_terminal_and_redacted() {
    for (prose, expected) in [
        (
            "oauth credential=raw-auth-secret",
            ProviderProseDiagnostic::Authentication,
        ),
        (
            "unauthorized token=raw-unauthorized-secret",
            ProviderProseDiagnostic::Authentication,
        ),
        (
            "token expired raw-token-secret",
            ProviderProseDiagnostic::Authentication,
        ),
        (
            "529 server overloaded raw-overload-detail",
            ProviderProseDiagnostic::Overload,
        ),
    ] {
        let (outcome, full_response, tool_state, state) = parse_lines(&format!("{prose}\n"));

        assert!(!outcome.found_result, "prose={prose}");
        assert_eq!(outcome.terminal_kind, None, "prose={prose}");
        assert_eq!(outcome.terminal_evidence_offset, None, "prose={prose}");
        assert!(full_response.is_empty());
        assert!(state.final_result.is_none());
        assert_eq!(tool_state.transcript_events.len(), 1);
        let event = &tool_state.transcript_events[0];
        assert_eq!(event.summary.as_deref(), Some(expected.summary()));
        assert_eq!(event.content, expected.redacted_content());
        assert!(!event.content.contains("raw-"));
    }
}

#[test]
fn unique_provider_prose_flood_uses_fixed_category_slots() {
    let mut input = String::new();
    for index in 0..500 {
        input.push_str(&format!("oauth unique-auth-secret-{index}\n"));
        input.push_str(&format!("529 server overloaded unique-overload-{index}\n"));
    }

    let (outcome, full_response, tool_state, state) = parse_lines(&input);

    assert!(!outcome.found_result);
    assert_eq!(outcome.terminal_kind, None);
    assert_eq!(outcome.terminal_evidence_offset, None);
    assert!(full_response.is_empty());
    assert!(state.final_result.is_none());
    assert_eq!(
        tool_state.transcript_events.len(),
        ProviderProseDiagnostic::COUNT
    );
    assert!(
        tool_state
            .transcript_events
            .iter()
            .all(|event| !event.content.contains("unique-"))
    );
}

#[test]
fn string_api_error_envelope_has_no_terminal_authority() {
    let envelope = "[API Error: unauthorized oauth token expired]";
    let (outcome, full_response, tool_state, state) = parse_lines(&format!("{envelope}\n"));

    assert!(!outcome.found_result);
    assert_eq!(outcome.terminal_kind, None);
    assert_eq!(outcome.terminal_evidence_offset, None);
    assert!(full_response.is_empty());
    assert!(state.final_result.is_none());
    assert_eq!(tool_state.transcript_events.len(), 1);
    assert_eq!(
        tool_state.transcript_events[0].content,
        ProviderProseDiagnostic::Authentication.redacted_content()
    );
}

#[test]
fn process_watcher_lines_treats_stop_hook_summary_as_soft_terminal_candidate() {
    let mut buffer = concat!(
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"tui reply\"}]},\"sessionId\":\"sess-tui\"}\n",
        "{\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\"sessionId\":\"sess-tui\",\"hookCount\":1,\"hasOutput\":true}\n",
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\" late tail\"}]},\"sessionId\":\"sess-tui\"}\n",
    )
    .to_string();
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    let outcome =
        process_watcher_lines(&mut buffer, &mut state, &mut full_response, &mut tool_state);

    assert!(!outcome.found_result);
    assert!(outcome.soft_terminal_candidate);
    assert_eq!(
        outcome.terminal_kind,
        Some(WatcherTerminalKind::SoftStopHookSummary)
    );
    assert_eq!(full_response, "tui reply late tail");
    assert_eq!(state.last_session_id.as_deref(), Some("sess-tui"));
    assert!(buffer.trim().is_empty());
}

#[test]
fn process_watcher_lines_for_turn_skips_pre_start_terminal_evidence() {
    let prior_assistant = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"old reply\"}]}}\n";
    let prior_stop =
        "{\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\"sessionId\":\"old\"}\n";
    let turn_start_offset = (prior_assistant.len() + prior_stop.len()) as u64;
    let mut buffer = format!("{prior_assistant}{prior_stop}");
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    let outcome = process_watcher_lines_for_turn(
        &mut buffer,
        &mut state,
        &mut full_response,
        &mut tool_state,
        Some(0),
        Some(turn_start_offset),
    );

    assert!(!outcome.found_result);
    assert!(!outcome.soft_terminal_candidate);
    assert_eq!(outcome.terminal_evidence_offset, None);
    assert_eq!(outcome.pre_turn_bytes_skipped, turn_start_offset as usize);
    assert!(full_response.is_empty());
    assert!(buffer.is_empty());
}

#[test]
fn process_watcher_lines_for_turn_keeps_valid_post_start_terminal_evidence() {
    let prior_assistant = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"old reply\"}]}}\n";
    let prior_stop =
        "{\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\"sessionId\":\"old\"}\n";
    let current_assistant = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"new reply\"}]}}\n";
    let current_result = "{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"new reply\",\"session_id\":\"new\"}\n";
    let turn_start_offset = (prior_assistant.len() + prior_stop.len()) as u64;
    let mut buffer = format!("{prior_assistant}{prior_stop}{current_assistant}{current_result}");
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    let outcome = process_watcher_lines_for_turn(
        &mut buffer,
        &mut state,
        &mut full_response,
        &mut tool_state,
        Some(0),
        Some(turn_start_offset),
    );

    assert!(outcome.found_result);
    assert_eq!(outcome.terminal_kind, Some(WatcherTerminalKind::HardResult));
    assert_eq!(
        outcome.terminal_evidence_offset,
        Some(turn_start_offset + current_assistant.len() as u64)
    );
    assert_eq!(outcome.pre_turn_bytes_skipped, turn_start_offset as usize);
    assert_eq!(full_response, "new reply");
    assert!(buffer.is_empty());

    let native = concat!(
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_message\",\"message\":\"ADK5071-native\"}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ADK5071-native\"}]}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"last_agent_message\":\"ADK5071-native\"}}\n",
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-restart.jsonl");
    std::fs::write(&path, format!("{prior_assistant}{prior_stop}{native}")).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    let mut buffer = raw[turn_start_offset as usize..].to_owned();
    let mut state = StreamLineState::new();
    let mut response = String::new();
    let mut tools = WatcherToolState::new();
    tools.set_provider(&ProviderKind::Codex);
    let outcome = process_watcher_lines_for_turn(
        &mut buffer,
        &mut state,
        &mut response,
        &mut tools,
        Some(turn_start_offset),
        Some(turn_start_offset),
    );
    assert!(
        outcome.found_result,
        "native completion must reach the restored watcher"
    );
    assert_eq!(
        response, "ADK5071-native",
        "native duplicate envelopes relay once"
    );
    assert_eq!(
        outcome.terminal_evidence_offset,
        Some(turn_start_offset + native.rfind("{\"type\":\"event_msg\"").unwrap() as u64)
    );
    assert!(buffer.is_empty());

    let call = "{\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"name\":\"exec_command\",\"call_id\":\"pending\",\"arguments\":\"{}\"}}\n";
    let output = "{\"type\":\"response_item\",\"payload\":{\"type\":\"function_call_output\",\"call_id\":\"pending\",\"output\":\"done\"}}\n";
    for commentary in [false, true] {
        let body = if commentary {
            native.replace(
                "\"role\":\"assistant\"",
                "\"role\":\"assistant\",\"phase\":\"commentary\"",
            )
        } else {
            native.to_string()
        };
        let mut buffer = format!("{call}{body}");
        let mut state = StreamLineState::new();
        let mut response = String::new();
        let mut tools = WatcherToolState::new();
        tools.set_provider(&ProviderKind::Codex);
        let pending = process_watcher_lines(&mut buffer, &mut state, &mut response, &mut tools);
        assert!(
            !pending.found_result,
            "task_complete cannot bypass pending tool balance"
        );
        buffer.push_str(output);
        let completed = process_watcher_lines(&mut buffer, &mut state, &mut response, &mut tools);
        assert!(completed.found_result);
        assert_eq!(
            response, "ADK5071-native",
            "commentary fallback must not duplicate prose"
        );
    }
    let fallback = "first line\nsecond line";
    let terminal = serde_json::json!({"type":"event_msg", "payload":{
        "type":"task_complete", "last_agent_message":fallback
    }});
    let mut buffer = format!("{call}{output}{terminal}\n");
    let mut state = StreamLineState::new();
    let mut response = String::new();
    let mut tools = WatcherToolState::new();
    tools.set_provider(&ProviderKind::Codex);
    let completed = process_watcher_lines(&mut buffer, &mut state, &mut response, &mut tools);
    assert!(completed.found_result);
    assert_eq!(
        response, fallback,
        "the watcher SendFull body retains multiline native tool fallback exactly once"
    );

    let item_only = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"unconfirmed\"}}\n";
    assert!(!parse_lines(item_only).0.found_result);
    let assistant = "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"on it\"}]}}\n";
    let mut buffer = format!("{assistant}{item_only}{call}");
    let mut state = StreamLineState::new();
    let mut response = String::new();
    let mut tools = WatcherToolState::new();
    tools.set_provider(&ProviderKind::Codex);
    let midturn = process_watcher_lines(&mut buffer, &mut state, &mut response, &mut tools);
    assert!(
        !midturn.found_result,
        "item completion is not turn completion"
    );
    assert!(
        buffer.is_empty(),
        "the subsequent tool call must be consumed"
    );
    buffer.push_str("{\"type\":\"turn.completed\"}\n");
    assert!(
        !process_watcher_lines(&mut buffer, &mut state, &mut response, &mut tools).found_result,
        "turn.completed cannot bypass the subsequent pending tool"
    );
    buffer.push_str(output);
    assert!(process_watcher_lines(&mut buffer, &mut state, &mut response, &mut tools).found_result);
    assert_eq!(response, "on it");
    let unknown = assistant.replace("output_text", "future_text");
    let mut buffer = format!("{assistant}{unknown}{{\"type\":\"turn.completed\"}}\n");
    let mut state = StreamLineState::new();
    let mut response = String::new();
    let mut tools = WatcherToolState::new();
    tools.set_provider(&ProviderKind::Codex);
    assert!(
        !process_watcher_lines(&mut buffer, &mut state, &mut response, &mut tools).found_result,
        "unknown final content cannot turn earlier commentary into a complete answer"
    );
}

#[test]
fn process_watcher_lines_splits_late_user_prompt_after_assistant_text() {
    let mut buffer = concat!(
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"previous reply\"}]},\"sessionId\":\"sess-tui\"}\n",
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"ssh direct prompt\"}]},\"sessionId\":\"sess-tui\"}\n",
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"ssh direct reply\"}]},\"sessionId\":\"sess-tui\"}\n",
    )
    .to_string();
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    let outcome =
        process_watcher_lines(&mut buffer, &mut state, &mut full_response, &mut tool_state);

    assert!(!outcome.found_result);
    assert!(outcome.soft_terminal_candidate);
    assert_eq!(
        outcome.terminal_kind,
        Some(WatcherTerminalKind::SoftUserBoundary)
    );
    assert_eq!(full_response, "previous reply");
    assert!(
        buffer.contains("ssh direct prompt"),
        "the next turn must remain buffered for the following watcher pass"
    );
    assert!(!buffer.contains("previous reply"));
}

#[test]
fn process_watcher_lines_does_not_split_tool_result_user_messages() {
    let mut buffer = concat!(
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"using tool\"},{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{}}]},\"sessionId\":\"sess-tui\"}\n",
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"content\":\"done\"}]},\"sessionId\":\"sess-tui\"}\n",
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\" after tool\"}]},\"sessionId\":\"sess-tui\"}\n",
    )
    .to_string();
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    let outcome =
        process_watcher_lines(&mut buffer, &mut state, &mut full_response, &mut tool_state);

    assert!(!outcome.soft_terminal_candidate);
    assert_eq!(full_response, "using tool after tool");
    assert!(buffer.trim().is_empty());
}

#[test]
fn process_watcher_lines_omits_bulk_success_and_keeps_following_assistant_text() {
    let raw = format!("bulk-secret-{}", "x".repeat(9 * 1024));
    let mut buffer = format!(
        "{}\n{}\n",
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{
                "type": "tool_result", "content": raw, "is_error": false
            }]}
        }),
        serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "text", "text": "relay survived"}]}
        })
    );
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();
    let outcome =
        process_watcher_lines(&mut buffer, &mut state, &mut full_response, &mut tool_state);
    assert!(!outcome.soft_terminal_candidate && buffer.is_empty());
    assert_eq!(full_response, "relay survived");
}

#[test]
fn process_watcher_lines_strips_leading_tui_no_response_before_result() {
    for (text, expected) in [
        ("No response requested.\n\nreal answer", "real answer"),
        ("No response requested.", ""),
    ] {
        let assistant = serde_json::json!({
            "type": "assistant", "message": {"content": [{"type": "text", "text": text}]},
            "sessionId": "sess-tui",
        });
        let result =
            r#"{"type":"result","subtype":"success","result":"done","session_id":"sess-tui"}"#;
        let (outcome, response, _, _) = parse_lines(&format!("{assistant}\n{result}\n"));
        assert!(outcome.found_result);
        assert_eq!(outcome.assistant_text_seen, !expected.is_empty());
        assert_eq!(response, expected);
    }
}

#[test]
fn process_watcher_lines_suppresses_cumulative_codex_wrapper_result_usage() {
    for (label, session, wrapper_input, model_input, cache_read, output) in [
        ("early Codex", "sess-cdx", Some(30_000), 400, 600, 50),
        (
            "blind-window Codex",
            "sess-cdx",
            Some(500_000),
            100_000,
            400_000,
            400,
        ),
        (
            "cumulative Codex",
            "sess-cdx",
            Some(4_367_152),
            344_752,
            4_022_400,
            1_280,
        ),
        ("non-Codex cap", "sess-x", None, 3_000_000, 1_000_000, 120),
    ] {
        let text = if wrapper_input.is_some() {
            "codex reply"
        } else {
            "reply"
        };
        let assistant = serde_json::json!({
            "type": "assistant", "message": {"content": [{"type": "text", "text": text}]},
        });
        let mut result = serde_json::json!({
            "type": "result", "subtype": "success", "result": text, "session_id": session,
            "duration_ms": 12, "usage": {
                "input_tokens": model_input, "cache_read_input_tokens": cache_read, "output_tokens": output,
            },
        });
        if let Some(input) = wrapper_input {
            result["input_tokens"] = serde_json::json!(input);
            result["output_tokens"] = serde_json::json!(output);
        }
        let (outcome, _, _, state) = parse_lines(&format!("{assistant}\n{result}\n"));
        assert!(outcome.found_result, "{label}");
        assert!(!state.saw_per_message_usage, "{label}");
        let usage = crate::db::turns::TurnTokenUsage {
            input_tokens: state.accum_input_tokens,
            cache_create_tokens: state.accum_cache_create_tokens,
            cache_read_tokens: state.accum_cache_read_tokens,
            output_tokens: state.accum_output_tokens,
        };
        assert_eq!(
            usage,
            crate::db::turns::TurnTokenUsage::default(),
            "{label}"
        );
        assert_eq!(usage.context_occupancy_input_tokens(), 0, "{label}");
    }
}

#[test]
fn claude_output_counts_one_latest_snapshot_per_request() {
    let row = |id: &str, message_id: &str, count: u64| {
        let mut row = serde_json::json!({"type":"assistant","message":{"model":"fixture","usage":{
            "input_tokens":count+1,"cache_read_input_tokens":3,"cache_creation_input_tokens":2,"output_tokens":count
        },"content":[]}});
        if !id.is_empty() {
            row["requestId"] = id.into();
        }
        if !message_id.is_empty() {
            row["message"]["id"] = message_id.into();
        }
        format!("{row}\n")
    };
    let mut log = String::new();
    for (request, message, count) in [
        ("a", "first", 4),
        ("b", "", 5),
        ("a", "second", 12),
        ("a", "", 9),
        ("a", "", 9),
        ("", "a", 3),
        ("", "a", 8),
        ("", "", 6),
        ("", "", 6),
    ] {
        log.push_str(&row(request, message, count));
    }
    log.push_str("{\"type\":\"result\",\"usage\":{\"output_tokens\":500}}\n");
    let (outcome, _, _, state) = parse_lines(&log);
    assert!(outcome.found_result);
    assert_eq!(state.accum_output_tokens, 34);
    assert_eq!(state.accum_input_tokens, 7);
    assert_eq!(
        (
            state.accum_cache_read_tokens,
            state.accum_cache_create_tokens
        ),
        (3, 2)
    );
}

#[test]
fn process_watcher_lines_keeps_per_call_terminal_usage_fallback() {
    let mut buffer = concat!(
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"assistant reply\"}]}}\n",
        "{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"assistant reply\",\"session_id\":\"session-fixture\",\"duration_ms\":7,\"cost_usd\":0.15,\"total_cost_usd\":2.99,\"queued_ms\":0,\"waiting_ms\":2,\"usage\":{\"input_tokens\":1200,\"cache_read_input_tokens\":300,\"cache_creation_input_tokens\":80,\"output_tokens\":256}}\n",
    )
    .to_string();
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    let outcome =
        process_watcher_lines(&mut buffer, &mut state, &mut full_response, &mut tool_state);

    assert!(outcome.found_result);
    assert!(!state.saw_per_message_usage);
    assert_eq!(state.accum_input_tokens, 1200);
    assert_eq!(state.accum_cache_read_tokens, 300);
    assert_eq!(state.accum_cache_create_tokens, 80);
    assert_eq!(state.accum_output_tokens, 256);
    let result = serde_json::to_value(tool_state.transcript_events.last().unwrap()).unwrap();
    assert_eq!(result["cost_usd"], 0.15);
    assert_eq!(result["queued_ms"], 0);
    assert_eq!(result["waiting_ms"], 2);
}

#[test]
fn process_watcher_lines_strips_tui_no_response_before_stop_hook_summary() {
    let mut buffer = concat!(
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"No response requested.\\n\\nssh direct answer\"}]},\"sessionId\":\"sess-tui\"}\n",
        "{\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\"sessionId\":\"sess-tui\",\"hookCount\":1,\"hasOutput\":true}\n",
    )
    .to_string();
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    let outcome =
        process_watcher_lines(&mut buffer, &mut state, &mut full_response, &mut tool_state);

    assert!(!outcome.found_result);
    assert!(outcome.soft_terminal_candidate);
    assert_eq!(full_response, "ssh direct answer");
}

fn assistant_text_line(text: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "message": {"content": [{"type": "text", "text": text}]},
        "sessionId": "sess-4275",
    })
    .to_string()
        + "\n"
}

fn assistant_tool_use_line(name: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "message": {"content": [{
            "type": "tool_use",
            "name": name,
            "input": {"command": "timeout 5 sleep 10"},
        }]},
        "sessionId": "sess-4275",
    })
    .to_string()
        + "\n"
}

fn watcher_full_response_for_two_segments(first: &str, second: &str) -> String {
    let mut buffer = String::new();
    buffer.push_str(&assistant_text_line(first));
    buffer.push_str(&assistant_text_line(second));
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();
    process_watcher_lines(&mut buffer, &mut state, &mut full_response, &mut tool_state);
    full_response
}

#[test]
fn process_watcher_lines_inserts_boundary_between_tool_split_assistant_segments() {
    let mut buffer = String::new();
    buffer.push_str(&assistant_text_line("필요한 명령어를 정리합니다."));
    buffer.push_str(&assistant_tool_use_line("Bash"));
    buffer.push_str(&assistant_text_line("macOS엔 timeout이 없네요."));

    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    process_watcher_lines(&mut buffer, &mut state, &mut full_response, &mut tool_state);

    assert!(
        full_response.contains("정리합니다.\n\nmacOS"),
        "split assistant segments must gain a blank-line boundary, got: {full_response:?}"
    );
}

#[test]
fn process_watcher_lines_keeps_decimal_across_split_segments() {
    for (first, second, join, separated) in [
        ("버전은 1.", "2로 올렸습니다.", Some("1.2"), false),
        (
            "설정은 config.",
            "yaml에 있습니다.",
            Some("config.yaml"),
            false,
        ),
        ("- 첫 항목.", "- 다음 항목", None, false),
        (
            "```bash\necho complete.",
            "echo two\n```",
            Some("complete.echo two"),
            false,
        ),
        (
            "```bash\necho hi\n```\n실행을 완료했습니다.",
            "다음 단계로 넘어갑니다.",
            Some("완료했습니다.\n\n다음"),
            true,
        ),
        (
            "이 작업은 계속",
            "진행됩니다.",
            Some("계속진행됩니다"),
            false,
        ),
    ] {
        let full = watcher_full_response_for_two_segments(first, second);
        assert_eq!(
            full.contains("\n\n"),
            separated,
            "{first:?} + {second:?}: {full:?}"
        );
        if let Some(join) = join {
            assert!(full.contains(join), "{join:?}: {full:?}");
        }
    }
}

#[test]
fn process_watcher_lines_for_turn_large_pinned_turn_keeps_offsets_and_tail() {
    let delta = |text: &str| {
        serde_json::json!({"type": "content_block_delta", "delta": {"text": text}}).to_string()
            + "\n"
    };
    let prompt = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"다음 질문\"}]}}\n";
    let mut pre_turn = String::new();
    for i in 0..10_000 {
        pre_turn.push_str(&assistant_text_line(&format!("이전 답변 {i}")));
        pre_turn.push_str(match i % 1_000 {
            0 => prompt,
            7 => "\n",
            9 => "plain prose\n",
            _ => "",
        });
    }
    let (mut turn, mut expected_response) = (String::new(), String::new());
    for i in 0..20_000 {
        let text = format!("줄{i} ");
        turn.push_str(&delta(&text));
        expected_response.push_str(&text);
    }
    let rest = format!(
        "{prompt}{}{{\"type\":\"content_block_delta\",\"delta\":{{\"text\":\"부분",
        delta("다음 답변")
    );
    let start = 7_000u64;
    let turn_start = start + pre_turn.len() as u64;
    let boundary = turn_start + turn.len() as u64;
    let mut buffer = format!("{pre_turn}{turn}{rest}");
    let (mut state, mut tools) = (StreamLineState::new(), WatcherToolState::new());
    let mut response = String::new();

    let outcome = process_watcher_lines_for_turn(
        &mut buffer,
        &mut state,
        &mut response,
        &mut tools,
        Some(start),
        Some(turn_start),
    );
    assert_eq!(outcome.pre_turn_bytes_skipped, pre_turn.len());
    assert_eq!(
        outcome.terminal_kind,
        Some(WatcherTerminalKind::SoftUserBoundary)
    );
    assert_eq!(outcome.terminal_evidence_offset, Some(boundary));
    assert_eq!(response, expected_response);
    assert_eq!(buffer, rest);

    buffer.push_str("\"}}\n");
    for _ in 0..3 {
        let (outcome, consumed) = scan_watcher_lines_for_turn(
            &buffer,
            &mut state,
            &mut response,
            &mut tools,
            Some(boundary),
            Some(turn_start),
        );
        assert_eq!(consumed, 0, "a pinned rescan must not cut the buffer front");
        assert_eq!(outcome.terminal_evidence_offset, Some(boundary));
    }
    assert_eq!(response, expected_response);

    let mut next_response = String::new();
    let outcome = process_watcher_lines_for_turn(
        &mut buffer,
        &mut state,
        &mut next_response,
        &mut tools,
        Some(boundary),
        Some(boundary),
    );
    assert!(!outcome.soft_terminal_candidate);
    assert_eq!(outcome.pre_turn_bytes_skipped, 0);
    assert_eq!(next_response, "다음 답변부분");
    assert!(buffer.is_empty());
}

#[test]
fn i9075_native_codex_error_leaves_successor_unread() {
    let fixture = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/tui_input/codex-task-complete-error.jsonl"
    ));
    let (ours, next) = fixture.split_at(fixture.split_inclusive('\n').take(3).map(str::len).sum());
    let (start, complete) = next.split_once('\n').unwrap();
    let answer = serde_json::json!({"type":"response_item","payload":{
        "type":"message","role":"assistant","content":[{"type":"output_text","text":"next answer"}]
    }});
    let next = format!("{start}\n{answer}\n{complete}");
    let mut buffer = format!("{ours}{next}");
    let mut tools = WatcherToolState::new();
    tools.set_provider(&ProviderKind::Codex);
    let mut response = String::new();
    let outcome = process_watcher_lines(
        &mut buffer,
        &mut StreamLineState::new(),
        &mut response,
        &mut tools,
    );
    assert!(outcome.found_result);
    assert_eq!(outcome.terminal_kind, Some(WatcherTerminalKind::HardResult));
    assert_eq!(buffer, next);
    assert!(!response.contains("next answer"));
    let error = tools.transcript_events.last().unwrap();
    assert_eq!(error.kind, SessionTranscriptEventKind::Error);
    assert!(error.content.contains("Dec 13th, 2026 10:29 AM"));
    assert!(error.content.contains("usage_limit_exceeded"));
}

#[test]
fn native_codex_transcript_uses_only_its_own_context() {
    let start = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"ours"}}"#;
    let own = r#"{"type":"turn_context","payload":{"turn_id":"ours","model":"gpt-native"}}"#;
    let other = r#"{"type":"turn_context","payload":{"turn_id":"next","model":"other"}}"#;
    let terminal = r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"ours","last_agent_message":"answer"}}"#;
    let prefix = format!("{start}\n{own}\n");
    for (context, expected) in [
        (format!("{prefix}{other}"), Some("gpt-native")),
        (format!("{start}\n{other}"), None),
        (
            format!("{prefix}{}", own.replace("gpt-native", "changed")),
            None,
        ),
    ] {
        let mut tools = WatcherToolState::new();
        tools.set_provider(&ProviderKind::Codex);
        let mut response = String::new();
        let mut buffer = format!("{context}\n{terminal}\n");
        process_watcher_lines(
            &mut buffer,
            &mut StreamLineState::new(),
            &mut response,
            &mut tools,
        );
        let result = serde_json::to_value(tools.transcript_events.last().unwrap()).unwrap();
        assert_eq!(result["kind"], "result");
        assert_eq!(result["content"], "answer");
        assert_eq!(
            result.get("model").and_then(serde_json::Value::as_str),
            expected
        );
    }
}

#[test]
fn native_codex_completed_items_become_timed_spans() {
    use crate::db::session_transcripts::headless_final_message;
    use serde_json::{Value, json};

    let opened: chrono::DateTime<chrono::Utc> = "2026-12-05T03:00:00.250Z".parse().unwrap();
    let at = |ms: i64| json!(opened.timestamp_millis() + ms);
    let item = |turn: &str, kind: &str, id: &str, from: Value, to: Value| {
        json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,
            "started_at_ms":from,"completed_at_ms":to,
            "item":{"type":kind,"id":id,"command":["pwd"]}}})
    };
    let command = |id: &str, from, to| item("ours", "CommandExecution", id, from, to);
    let mut rows = vec![
        json!({"type":"event_msg","timestamp":opened,
            "payload":{"type":"task_started","turn_id":"ours"}}),
        command("command", at(100), at(350)),
        item("ours", "McpToolCall", "mcp", at(400), at(400)),
        item("next", "CommandExecution", "other-turn", at(100), at(350)),
        item("ours", "AgentMessage", "message", at(100), at(350)),
        command("reversed", at(350), at(100)),
        command("before-the-turn", at(-1), at(100)),
        command("no-start", Value::Null, at(100)),
        command("no-end", at(100), Value::Null),
        command("", at(100), at(350)),
        command("   ", at(100), at(350)),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"answer"}]}}),
        command("after-the-answer", at(500), at(900)),
    ];
    rows.extend((0..600).map(|n| command(&format!("flood-{n}"), at(n), at(n))));
    rows.push(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"ours"}}));
    let mut buffer: String = rows.iter().map(|row| format!("{row}\n")).collect();
    let mut tools = WatcherToolState::new();
    tools.set_provider(&ProviderKind::Codex);
    let (mut state, mut response) = (StreamLineState::new(), String::new());
    let outcome = process_watcher_lines(&mut buffer, &mut state, &mut response, &mut tools);
    assert!(outcome.found_result);
    assert_eq!(response, "answer");

    let events = serde_json::to_value(&tools.transcript_events).unwrap();
    let (result, rest) = events.as_array().unwrap().split_last().unwrap();
    let spans: Vec<_> = rest.iter().filter(|e| e["kind"] == "task").collect();
    let span = |name: &str, id: &str, offset_ms: i64, exec_ms: u64| {
        json!({"kind":"task","tool_name":name,"is_error":false,"span_id":id,
            "offset_ms":offset_ms,"exec_ms":exec_ms})
    };
    let expected = [
        span("CommandExecution", "command", 100, 250),
        span("McpToolCall", "mcp", 400, 0),
        span("CommandExecution", "after-the-answer", 500, 400),
    ];
    assert_eq!(spans.len(), 512, "a turn keeps a bounded number of spans");
    assert!(spans.iter().copied().take(3).eq(&expected));

    let mut answer = result.clone();
    answer["kind"] = json!("assistant");
    let saved = json!([answer, expected[2], result, expected[2]]);
    let answer = headless_final_message("codex", &saved).unwrap();
    assert_eq!(
        answer.text, "answer",
        "a late command never hides the answer"
    );
}
