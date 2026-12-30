use super::*;
use crate::services::session_backend::StreamLineState;

fn parse_lines(input: &str) -> (String, WatcherToolState, StreamLineState) {
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();
    process_watcher_lines(input, &mut state, &mut full_response, &mut tool_state);
    (full_response, tool_state, state)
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
    let buffer: String = rows.iter().map(|row| format!("{row}\n")).collect();
    let (_, watcher, _) = parse_lines(&buffer);
    let mut tools = WatcherToolState::for_native_claude_run(
        Some("2026-12-05T03:00:00Z".parse().unwrap()),
        "native",
    );
    let mut response = String::new();
    process_watcher_lines(
        &buffer,
        &mut StreamLineState::new(),
        &mut response,
        &mut tools,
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
    let buffer: String = records.iter().map(|r| format!("{r}\n")).collect();
    let mut tools = WatcherToolState::for_native_claude_run(None, "native");
    process_watcher_lines(
        &buffer,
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
    let buffer: String = records.iter().map(|row| format!("{row}\n")).collect();
    let mut tools = WatcherToolState::for_native_claude_run(
        Some("2026-12-05T03:00:00Z".parse().unwrap()),
        "native",
    );
    process_watcher_lines(
        &buffer,
        &mut StreamLineState::new(),
        &mut String::new(),
        &mut tools,
    );
    let temp = tempfile::tempdir().unwrap();
    tools.attach_native_claude_tools(&temp.path().join("native.jsonl"));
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
        native_claude_row("assistant", 120, call("after", "Bash")),
        native_claude_row("user", 260, done("before")),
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
            (Some("after"), Some(260), None),
        ]
    );
}

#[test]
fn native_claude_calls_queued_behind_a_bash_are_timed_from_its_end() {
    use serde_json::json;

    let call = |id: &str, name| json!({"type":"tool_use","id":id,"name":name,"input":{}});
    let done = |id: &str| json!({"type":"tool_result","tool_use_id":id,"content":"done"});
    let events = native_claude_events(&[
        native_claude_row("assistant", 100, call("sleep-3", "Bash")),
        native_claude_row("assistant", 110, call("sleep-1", "Bash")),
        native_claude_row("user", 415, done("sleep-3")),
        native_claude_row("user", 533, done("sleep-1")),
        native_claude_row("assistant", 600, call("short", "Read")),
        native_claude_row("assistant", 610, call("long", "Read")),
        native_claude_row("user", 700, done("short")),
        native_claude_row("user", 800, done("long")),
    ]);
    let timed: Vec<_> = events
        .iter()
        .map(|event| (event.span_id.as_deref(), event.offset_ms, event.exec_ms))
        .collect();
    assert_eq!(
        timed,
        [
            (Some("sleep-3"), Some(100), Some(315)),
            (Some("sleep-1"), Some(110), Some(118)),
            (Some("short"), Some(600), Some(100)),
            (Some("long"), Some(610), Some(190)),
        ]
    );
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
    let reasoning = serde_json::json!({"type": "response_item", "payload": {
        "type": "reasoning", "encrypted_content": private,
        "summary": [{"type": "summary_text", "text": private}]
    }});
    let mut tool_state = WatcherToolState::new();
    tool_state.set_provider(&ProviderKind::Codex);
    let mut full_response = String::new();
    process_watcher_lines(
        &reasoning.to_string(),
        &mut StreamLineState::new(),
        &mut full_response,
        &mut tool_state,
    );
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
        let (full_response, tool_state, state) = parse_lines(&input);

        assert!(state.final_result.is_some(), "diagnostic={diagnostic}");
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
        let (full_response, tool_state, state) = parse_lines(&format!("{prose}\n"));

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

    let (full_response, tool_state, state) = parse_lines(&input);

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
    let (full_response, tool_state, state) = parse_lines(&format!("{envelope}\n"));

    assert!(full_response.is_empty());
    assert!(state.final_result.is_none());
    assert_eq!(tool_state.transcript_events.len(), 1);
    assert_eq!(
        tool_state.transcript_events[0].content,
        ProviderProseDiagnostic::Authentication.redacted_content()
    );
}

#[test]
fn process_watcher_lines_does_not_split_tool_result_user_messages() {
    let buffer = concat!(
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"using tool\"},{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{}}]},\"sessionId\":\"sess-tui\"}\n",
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"content\":\"done\"}]},\"sessionId\":\"sess-tui\"}\n",
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\" after tool\"}]},\"sessionId\":\"sess-tui\"}\n",
    )
    .to_string();
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    process_watcher_lines(&buffer, &mut state, &mut full_response, &mut tool_state);

    assert_eq!(full_response, "using tool after tool");
}

#[test]
fn process_watcher_lines_omits_bulk_success_and_keeps_following_assistant_text() {
    let raw = format!("bulk-secret-{}", "x".repeat(9 * 1024));
    let buffer = format!(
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
    process_watcher_lines(&buffer, &mut state, &mut full_response, &mut tool_state);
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
        let (response, _, state) = parse_lines(&format!("{assistant}\n{result}\n"));
        assert!(state.final_result.is_some());
        assert_eq!(response, expected);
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
    let (_, _, state) = parse_lines(&log);
    assert!(state.final_result.is_some());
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
    let buffer = concat!(
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"assistant reply\"}]}}\n",
        "{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"assistant reply\",\"session_id\":\"session-fixture\",\"duration_ms\":7,\"cost_usd\":0.15,\"total_cost_usd\":2.99,\"queued_ms\":0,\"waiting_ms\":2,\"usage\":{\"input_tokens\":1200,\"cache_read_input_tokens\":300,\"cache_creation_input_tokens\":80,\"output_tokens\":256}}\n",
    )
    .to_string();
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    process_watcher_lines(&buffer, &mut state, &mut full_response, &mut tool_state);

    assert!(state.final_result.is_some());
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
    let buffer = concat!(
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"No response requested.\\n\\nssh direct answer\"}]},\"sessionId\":\"sess-tui\"}\n",
        "{\"type\":\"system\",\"subtype\":\"stop_hook_summary\",\"sessionId\":\"sess-tui\",\"hookCount\":1,\"hasOutput\":true}\n",
    )
    .to_string();
    let mut state = StreamLineState::new();
    let mut full_response = String::new();
    let mut tool_state = WatcherToolState::new();

    process_watcher_lines(&buffer, &mut state, &mut full_response, &mut tool_state);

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
    process_watcher_lines(&buffer, &mut state, &mut full_response, &mut tool_state);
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

    process_watcher_lines(&buffer, &mut state, &mut full_response, &mut tool_state);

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
fn i9075_native_codex_error_is_stored_with_its_diagnostic() {
    let fixture = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/tui_input/codex-task-complete-error.jsonl"
    ));
    let ours: String = fixture.split_inclusive('\n').take(3).collect();
    let mut tools = WatcherToolState::new();
    tools.set_provider(&ProviderKind::Codex);
    let mut state = StreamLineState::new();
    process_watcher_lines(&ours, &mut state, &mut String::new(), &mut tools);
    assert!(state.final_result.is_some());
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
        let buffer = format!("{context}\n{terminal}\n");
        process_watcher_lines(
            &buffer,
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
    let buffer: String = rows.iter().map(|row| format!("{row}\n")).collect();
    let mut tools = WatcherToolState::new();
    tools.set_provider(&ProviderKind::Codex);
    let (mut state, mut response) = (StreamLineState::new(), String::new());
    process_watcher_lines(&buffer, &mut state, &mut response, &mut tools);
    assert!(state.final_result.is_some());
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

#[cfg(unix)]
fn read_native_rows(
    provider: &str,
    rows: &[&str],
    skip_opener: bool,
) -> super::super::terminal_handler::native_supply::native_completion::RunFold {
    use crate::domain::human_input::native_source::Source;
    use crate::services::chat::finish::terminal_handler::native_supply::native_completion::RunFold;
    use std::io::Write;
    let mut log = tempfile::NamedTempFile::new().unwrap();
    for row in rows {
        writeln!(log, "{row}").unwrap();
    }
    let source = Source {
        origin: Source::origin(
            serde_json::Value::Null,
            provider.into(),
            "native".into(),
            log.path().into(),
        ),
        file: [0, 0],
        offset: 0,
        binding_watermark: None,
    };
    let file = log.as_file();
    let start = if skip_opener {
        rows[0].len() as u64 + 1
    } else {
        0
    };
    let range = (start, file.metadata().unwrap().len());
    let mut fold = RunFold::open(&source, Some(0), range, file).unwrap();
    fold.read(range, file).unwrap();
    fold
}

#[cfg(unix)]
#[test]
fn codex_completion_without_timing_keeps_the_final_answer() {
    let fold = read_native_rows(
        "codex",
        &[
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"ours"}}"#,
            r#"{"type":"event_msg","payload":{"type":"item_started","turn_id":"ours","item":{"type":"CommandExecution","id":"c1"}}}"#,
            r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"ours","item":{"type":"CommandExecution","id":"c1"}}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","id":"answer","phase":"final_answer","content":[{"type":"output_text","text":"still here"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"ours"}}"#,
        ],
        false,
    );
    assert!(fold.answer().contains("still here"));
}

#[cfg(unix)]
#[test]
fn claude_followup_keeps_terminal_notice_and_marks_direct_input_without_storing_it() {
    let fold = read_native_rows(
        "claude",
        &[
            r#"{"type":"user","uuid":"first","origin":{"kind":"task-notification"},"message":{"content":"<task-notification><tool-use-id>nested</tool-use-id><status>completed</status><summary>Agent is waiting on its own background work</summary></task-notification>"}}"#,
            r#"{"type":"user","uuid":"direct","message":{"content":"private interrupt"}}"#,
            r#"{"type":"user","uuid":"second","origin":{"kind":"task-notification"},"message":{"content":"<task-notification><tool-use-id>mine</tool-use-id><status>completed</status><summary>done</summary></task-notification>"}}"#,
        ],
        false,
    );
    let events = serde_json::to_value(fold.events()).unwrap();
    assert!(!events.to_string().contains("private interrupt"));
    let rows = events.as_array().unwrap();
    assert!(rows.iter().any(|row| row["kind"] == "user"));
    let closed: Vec<_> = rows
        .iter()
        .filter(|row| row["kind"] == "task" && row["status"] == "completed")
        .filter_map(|row| row["span_id"].as_str())
        .collect();
    assert_eq!(closed, ["mine"]);
}

#[cfg(unix)]
#[test]
fn ticketed_claude_turn_marks_first_mid_turn_input_after_opener() {
    let opener = r#"{"type":"user","uuid":"own","sessionId":"native","message":{"content":"delegation task"}}"#;
    let reply = r#"{"type":"assistant","uuid":"a1","sessionId":"native","message":{"role":"assistant","content":[{"type":"text","text":"private answer"}]}}"#;
    let marked = |rows: &[&str], skip| {
        let fold = read_native_rows("claude", rows, skip);
        let events = fold.events();
        assert!(
            !serde_json::to_string(events)
                .unwrap()
                .contains("private question")
        );
        events
            .iter()
            .any(|e| e.kind == SessionTranscriptEventKind::User)
    };
    for extra in [
        r#"{"type":"attachment","uuid":"steer1","sessionId":"native","attachment":{"type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},"prompt":"private question"}}"#,
        r#"{"type":"user","uuid":"second","message":{"content":"private question"}}"#,
        r#"{"type":"user","message":{"content":"private question"}}"#,
    ] {
        assert!(marked(&[opener, extra, reply], true), "{extra}");
    }
    for skip in [true, false] {
        assert!(!marked(
            &[
                opener,
                r#"{"type":"user","uuid":"brief","isCompactSummary":true,"message":{"content":"summary"}}"#,
                r#"{"type":"user","uuid":"brief2","is_compact_summary":true,"message":{"content":"summary"}}"#,
                r#"{"type":"user","uuid":"child","isSidechain":true,"message":{"content":"other"}}"#,
                r#"{"type":"user","uuid":"meta","isMeta":true,"message":{"content":"<task-notification>done</task-notification>"}}"#,
                reply
            ],
            skip
        ));
    }
}

#[cfg(unix)]
mod delegation_runs {
    use super::{native_claude_events, native_claude_row};
    use crate::db::session_transcripts::{
        PersistSessionTranscript as Row, RecentContextBoundary, RecentContextBoundaryKind,
        SessionTranscriptEvent as Event, SessionTranscriptEventKind as Kind,
        begin_ticketless_run_pg, persist_turn_db, record_recent_context_boundary,
    };
    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    use crate::services::agents::delegation::*;
    use serde_json::{Value, json};
    use sqlx::PgPool;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Replies(Mutex<Vec<RequesterWake>>);

    #[async_trait::async_trait]
    impl RequesterWaker for Replies {
        async fn edit(&self, _: &DelegationOrigin, _: u64, _: &Value) -> Result<(), String> {
            Ok(())
        }
        async fn wake(&self, _: &PgPool, wake: RequesterWake) -> Result<WakeOutcome, String> {
            self.0.lock().unwrap().push(wake);
            Ok(WakeOutcome::Submitted)
        }
    }

    async fn assign(pool: &PgPool, child: bool, parent: Option<&str>, target: u64) -> String {
        let (from, to, channel) = if child {
            ("worker-a", "worker-b", 7340901)
        } else {
            ("requester", "worker-a", 7000001)
        };
        let h = handoff_origin(pool, from, to, true, None, None, None)
            .await
            .unwrap();
        let terms = DelegationTerms {
            requester_agent: Some(from.into()),
            requester_channel: channel,
            requester_provider: "claude".into(),
            ..Default::default()
        }
        .with_parent(parent);
        record_target(pool, h.metadata.as_ref(), target, &terms, None)
            .await
            .unwrap();
        h.delegation.unwrap().origin.id()
    }

    async fn save(
        pool: &PgPool,
        turn: &str,
        provider: &str,
        origin: Option<&str>,
        mut events: Vec<Event>,
        text: &str,
    ) {
        let worker = if turn.contains(":7340902:") {
            "worker-b"
        } else {
            "worker-a"
        };
        let channel = turn.split(':').nth(1).unwrap();
        events.push(Event {
            content: text.into(),
            status: Some("success".into()),
            ..Event::new(Kind::Assistant)
        });
        let session = format!("{provider}/discord_0123456789abcdef/test-node:fixture-{channel}");
        let row = Row {
            turn_id: turn,
            session_key: Some(&session),
            channel_id: Some(channel),
            agent_id: Some(worker),
            provider: Some(provider),
            user_message: if turn.starts_with("discord:") {
                "input"
            } else {
                ""
            },
            assistant_message: text,
            events: &events,
            duration_ms: Some(60000),
            turn_started_at_millis: None,
        };
        if turn.starts_with("claude-run:") {
            begin_ticketless_run_pg(pool, row, turn, chrono::Utc::now(), Default::default())
                .await
                .unwrap()
                .expect("new transcript")
                .commit()
                .await
                .unwrap();
        } else {
            persist_turn_db(Some(pool), row).await.unwrap();
        }
        if let Some(id) = origin {
            record_turn_receipt(
                pool,
                &TurnReceipt {
                    turn_id: turn,
                    channel_id: channel,
                    agent_id: Some(worker),
                    provider,
                    session_key: Some(&session),
                    started_at: None,
                    consumed_origin_ids: &[id.to_owned()],
                    outcome: TerminalOutcome::Completed,
                    confirmed_at: chrono::Utc::now(),
                },
            )
            .await
            .unwrap();
        }
    }

    fn start(id: &str, result: Value, refused: bool) -> Vec<Event> {
        let call = json!({"type":"tool_use","id":id,"name":"Agent","input":if refused {json!({"run_in_background":true})}else{json!({})}});
        let reply =
            json!({"type":"tool_result","tool_use_id":id,"content":"result","is_error":refused});
        let mut response = native_claude_row("user", 200, reply);
        response["toolUseResult"] = result;
        native_claude_events(&[native_claude_row("assistant", 100, call), response])
    }

    fn close(id: &str) -> Vec<Event> {
        native_claude_events(&[
            json!({"type":"user","uuid":"notice","origin":{"kind":"task-notification"},"message":{"content":format!("<task-notification><tool-use-id>{id}</tool-use-id><status>completed</status><summary>done</summary></task-notification>")}}),
        ])
    }

    async fn scenario(case: &str) {
        use crate::db::agents::insert_agent_channels_for_tests as seed;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        seed(&pool, "requester", Some("7000001"), None).await;
        seed(&pool, "worker-a", Some("7340901"), Some("7340903")).await;
        seed(&pool, "worker-b", Some("7340902"), None).await;
        let replies = Replies::default();
        let check = || wake_overdue_delegations(&pool, Some(&replies));
        let codex = case == "codex";
        let origin = assign(&pool, false, None, if codex { 7340903 } else { 7340901 }).await;
        let root = if codex {
            "discord:7340903:10"
        } else {
            "discord:7340901:10"
        };
        let mut first = match case {
            "codex" => vec![Event {
                span_id: Some("A".into()),
                tool_name: Some("CommandExecution".into()),
                status: Some("running".into()),
                ..Event::new(Kind::Task)
            }],
            "parent" => Vec::new(),
            "failed" | "same" => start("A", json!({"backgroundTaskId":"a"}), false),
            _ => start(
                "A",
                json!({"isAsync":true,"agentId":"a"}),
                case == "refused",
            ),
        };
        let failed = || {
            native_claude_events(&[
                json!({"type":"user","uuid":"notice","origin":{"kind":"task-notification"},
            "message":{"content":"<task-notification><task-id>a</task-id><tool-use-id>A</tool-use-id><status>failed</status><summary>Background command failed with exit code 1</summary></task-notification>"}}),
            ])
        };
        if case == "same" {
            first.extend(failed());
        }
        if case == "retired" {
            use crate::db::dispatched_sessions::hosted_execution::{
                HostedState, test_support as rows,
            };
            let owner = rows::owner("7340901");
            rows::insert_session(&pool, &rows::record(&owner, "n1", HostedState::Bound)).await;
            for event in first.iter_mut().filter(|e| e.kind == Kind::Task) {
                event.execution_id =
                    Some(crate::domain::outbound::key::outbound_full_fingerprint(&[
                        "n1",
                    ]));
            }
        }
        if matches!(case, "stop" | "human") {
            first.extend(start(
                "B",
                json!({"status":"async_launched","agentId":"ab"}),
                false,
            ));
        }
        let nested = matches!(case, "parent" | "followup");
        let child = if nested {
            let _other = assign(&pool, true, Some("discord:7340901:99"), 7340902).await;
            Some(assign(&pool, true, (case == "parent").then_some(root), 7340902).await)
        } else {
            None
        };
        save(
            &pool,
            root,
            if codex { "codex" } else { "claude" },
            Some(&origin),
            first,
            if matches!(case, "refused" | "same") {
                "fixed and passed"
            } else {
                "intermediate"
            },
        )
        .await;
        if !matches!(case, "refused" | "same") {
            check().await.unwrap();
            assert!(replies.0.lock().unwrap().is_empty());
        }
        let expected = match case {
            "chain" => {
                let mut next = close("A");
                next.extend(start("B", json!({"backgroundTaskId":"b"}), false));
                save(
                    &pool,
                    "claude-run:7340901:next",
                    "claude",
                    None,
                    next,
                    "second job",
                )
                .await;
                check().await.unwrap();
                assert!(replies.0.lock().unwrap().is_empty());
                save(
                    &pool,
                    "claude-run:7340901:done",
                    "claude",
                    None,
                    close("B"),
                    "last reply",
                )
                .await;
                "last reply"
            }
            "human" => {
                let mut next = close("A");
                next.extend(start("foreign", json!({"isAsync":true}), false));
                save(&pool, "discord:7340901:11", "claude", None, next, "private").await;
                check().await.unwrap();
                assert!(replies.0.lock().unwrap().is_empty());
                save(
                    &pool,
                    "claude-run:7340901:done",
                    "claude",
                    None,
                    close("B"),
                    "also private",
                )
                .await;
                "7340901"
            }
            "retired" => {
                use crate::db::dispatched_sessions::hosted_execution::{
                    HostedLookup, HostedLookupKey, load_hosted_execution_pg, retire_pg,
                    test_support as rows,
                };
                let key = HostedLookupKey::SessionKey(
                    "claude/discord_0123456789abcdef/test-node:fixture-7340901",
                );
                let HostedLookup::Found(row) = load_hosted_execution_pg(&pool, key).await else {
                    panic!("missing execution")
                };
                retire_pg(&pool, &row, &rows::owner("7340901"), "n1")
                    .await
                    .unwrap();
                "partial"
            }
            "codex" | "claude" => {
                let channel = root.split(':').nth(1).unwrap();
                record_recent_context_boundary(
                    Some(&pool),
                    channel,
                    &RecentContextBoundary {
                        kind: RecentContextBoundaryKind::Cleared,
                        previous_session: None,
                    },
                )
                .await
                .unwrap();
                "partial"
            }
            "stop" => {
                let events = start("stop", json!({"task_type":"agent","task_id":"a"}), false);
                save(
                    &pool,
                    "claude-run:7340901:stop",
                    "claude",
                    None,
                    events,
                    "stopped",
                )
                .await;
                check().await.unwrap();
                assert!(replies.0.lock().unwrap().is_empty());
                save(
                    &pool,
                    "claude-run:7340901:done",
                    "claude",
                    None,
                    close("B"),
                    "sibling",
                )
                .await;
                "sibling"
            }
            "failed" => {
                save(
                    &pool,
                    "claude-run:7340901:done",
                    "claude",
                    None,
                    failed(),
                    "fixed and passed",
                )
                .await;
                "fixed and passed"
            }
            "refused" | "same" => "fixed and passed",
            _ => {
                if case == "followup" {
                    save(
                        &pool,
                        "claude-run:7340901:next",
                        "claude",
                        None,
                        close("A"),
                        "delegated again",
                    )
                    .await;
                    check().await.unwrap();
                    assert!(replies.0.lock().unwrap().is_empty());
                }
                save(
                    &pool,
                    "discord:7340902:12",
                    "claude",
                    child.as_deref(),
                    vec![],
                    if case == "parent" {
                        r#"{"status":"failed","summary":"private"}"#
                    } else {
                        "private"
                    },
                )
                .await;
                check().await.unwrap();
                let wake = replies.0.lock().unwrap().pop().unwrap();
                assert_eq!(wake.channel, 7340901);
                assert!(replies.0.lock().unwrap().is_empty());
                save(
                    &pool,
                    "discord:7340901:13",
                    "claude",
                    Some(&wake.origin_id),
                    start("D", json!({"isAsync":true}), false),
                    "intermediate",
                )
                .await;
                check().await.unwrap();
                assert!(replies.0.lock().unwrap().is_empty());
                save(
                    &pool,
                    "claude-run:7340901:reply",
                    "claude",
                    None,
                    close("D"),
                    "last reply",
                )
                .await;
                "last reply"
            }
        };
        check().await.unwrap();
        let reply = replies.0.lock().unwrap().pop().unwrap();
        assert_eq!(reply.channel, 7000001);
        assert!(reply.prompt.contains(expected), "{}", reply.prompt);
        assert!(!reply.prompt.contains("private") && !reply.prompt.contains("intermediate"));
        assert!(replies.0.lock().unwrap().is_empty());
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn claude_delegation_waits_for_background_started_by_followup_pg() {
        scenario("chain").await;
    }
    #[tokio::test]
    async fn discord_turn_closes_only_its_own_delegated_task_pg() {
        scenario("human").await;
    }
    #[tokio::test]
    async fn cleared_or_retired_execution_releases_waiting_delegation_pg() {
        scenario("codex").await;
        scenario("claude").await;
        scenario("retired").await;
    }
    #[tokio::test]
    async fn failed_background_job_keeps_the_workers_final_answer_pg() {
        scenario("failed").await;
        scenario("same").await;
    }
    #[tokio::test]
    async fn refused_background_start_keeps_the_workers_final_answer_pg() {
        scenario("refused").await;
    }
    #[tokio::test]
    async fn direct_task_stop_closes_only_the_matched_delegation_pg() {
        scenario("stop").await;
    }
    #[tokio::test]
    async fn parent_delegation_waits_for_the_workers_reply_to_its_child_pg() {
        scenario("parent").await;
        scenario("followup").await;
    }
}
