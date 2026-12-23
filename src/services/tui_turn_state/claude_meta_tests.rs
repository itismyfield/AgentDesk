use super::*;

const PROMPT: &str = r#"{"type":"user","uuid":"u1","timestamp":"2026-10-22T02:30:59.000Z","permissionMode":"bypassPermissions","message":{"role":"user","content":"run the 90 second sleep probe"}}"#;
const ATTACHMENT: &str = r#"{"type":"attachment","uuid":"at1","timestamp":"2026-10-22T02:30:59.100Z","attachment":{"type":"todo_reminder"}}"#;
const TOOL_USE: &str = r#"{"type":"assistant","uuid":"a1","timestamp":"2026-10-22T02:31:02.007Z","message":{"id":"msg_1","role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"python3 -c \"import time; time.sleep(90)\""}}],"stop_reason":"tool_use"}}"#;
const TOOL_RESULT: &str = r#"{"type":"user","uuid":"u2","timestamp":"2026-10-22T02:32:32.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"done"}]}}"#;
const TEXT: &str = r#"{"type":"assistant","uuid":"a2","message":{"id":"msg_2","role":"assistant","content":[{"type":"text","text":"Starting the probe."}],"stop_reason":null}}"#;
const END_TURN: &str = r#"{"type":"assistant","uuid":"a3","message":{"id":"msg_3","role":"assistant","content":[{"type":"text","text":"DONE"}],"stop_reason":"end_turn"}}"#;
const STOP_HOOK: &str = r#"{"type":"system","subtype":"stop_hook_summary","uuid":"s1"}"#;
const TURN_DURATION: &str =
    r#"{"type":"system","subtype":"turn_duration","uuid":"s2","durationMs":93000}"#;
const RESULT: &str = r#"{"type":"result","result":"done","session_id":"s-prev"}"#;
const INTERRUPTED: &str = r#"{"type":"user","uuid":"u3","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#;
const LOCAL_COMMAND: &str = r#"{"type":"user","uuid":"u4","message":{"role":"user","content":"<local-command-stdout>Set model to Sonnet</local-command-stdout>"}}"#;
const PERMISSION_MODE: &str =
    r#"{"type":"permission-mode","permissionMode":"bypassPermissions","sessionId":"s1"}"#;
const TORN_PERMISSION_MODE: &str = r#"{"type":"permission-mode","permissionMode":"bypassPer"#;
/// The bundle Claude appended after the probe's tool call, `permission-mode` the only marker.
const META: [&str; 5] = [
    r#"{"type":"last-prompt","lastPrompt":"run the 90 second sleep probe","sessionId":"s1"}"#,
    r#"{"type":"ai-title","aiTitle":"Sleep probe","sessionId":"s1"}"#,
    r#"{"type":"mode","mode":"normal","sessionId":"s1"}"#,
    PERMISSION_MODE,
    r#"{"type":"atis-latch","sessionId":"s1"}"#,
];
const META_WITHOUT_MARKER: [&str; 4] = [META[0], META[1], META[2], META[4]];

fn transcript(parts: &[&[&str]]) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), parts.concat().join("\n")).unwrap();
    file
}

fn read(file: &tempfile::NamedTempFile) -> (TuiTurnState, Option<TuiReadyState>) {
    let ready = jsonl_ready_for_input(
        &ProviderKind::Claude,
        Some(RuntimeHandoffKind::ClaudeTui),
        file.path(),
        None,
    );
    (observe_claude_jsonl_turn_state(file.path()), ready)
}

// A tool call still running reads as Streaming and busy through the session records Claude
// appends after it, wherever the marker sits and even when it is torn.
#[test]
fn a_running_tool_reads_as_streaming_past_trailing_session_metadata() {
    let cases: [(&str, &[&[&str]]); 5] = [
        ("probe order", &[&[PROMPT, ATTACHMENT, TOOL_USE], &META]),
        (
            "marker and latch",
            &[&[PROMPT, TOOL_USE, PERMISSION_MODE, META[4]]],
        ),
        ("bundle twice", &[&[PROMPT, TOOL_USE], &META, &META]),
        (
            "torn marker last",
            &[
                &[PROMPT, TOOL_USE],
                &META_WITHOUT_MARKER,
                &[TORN_PERMISSION_MODE],
            ],
        ),
        (
            "metadata before the reply",
            &[&[PROMPT], &META, &[TOOL_USE]],
        ),
    ];
    for (name, parts) in cases {
        let file = transcript(parts);
        assert_eq!(
            read(&file),
            (TuiTurnState::Streaming, Some(TuiReadyState::Busy)),
            "{name}"
        );
    }
}

// A marker cannot revive an old terminal or hide active work. A completed reply followed only by
// known metadata is Idle; strict turn-finalization readers still require their own terminator.
#[test]
fn session_metadata_never_uncovers_an_idle_or_submitted_turn() {
    let cases: [(&str, &[&[&str]], TuiTurnState, bool); 12] = [
        (
            "stop hook and duration",
            &[
                &[
                    PROMPT,
                    TOOL_USE,
                    TOOL_RESULT,
                    END_TURN,
                    STOP_HOOK,
                    TURN_DURATION,
                ],
                &META,
            ],
            TuiTurnState::Idle,
            true,
        ),
        (
            "result",
            &[&[TOOL_USE, RESULT], &META],
            TuiTurnState::Unknown,
            true,
        ),
        (
            "torn marker after result",
            &[&[TOOL_USE, RESULT, TORN_PERMISSION_MODE]],
            TuiTurnState::Unknown,
            true,
        ),
        (
            "interrupt marker",
            &[&[PROMPT, TOOL_USE, INTERRUPTED], &META],
            TuiTurnState::Unknown,
            false,
        ),
        (
            "finished without marker",
            &[
                &[PROMPT, END_TURN, STOP_HOOK, TURN_DURATION],
                &META_WITHOUT_MARKER,
            ],
            TuiTurnState::Idle,
            true,
        ),
        (
            "reply before its stop hook",
            &[&[PROMPT, TOOL_USE, TOOL_RESULT, END_TURN], &META],
            TuiTurnState::Idle,
            false,
        ),
        (
            "text block",
            &[&[PROMPT, TEXT], &META],
            TuiTurnState::Unknown,
            false,
        ),
        (
            "tool result",
            &[&[PROMPT, TOOL_USE, TOOL_RESULT], &META],
            TuiTurnState::Unknown,
            false,
        ),
        (
            "local command",
            &[&[TOOL_USE, RESULT, LOCAL_COMMAND, PERMISSION_MODE]],
            TuiTurnState::Unknown,
            false,
        ),
        (
            "new prompt",
            &[&[TOOL_USE, RESULT, PROMPT], &META],
            TuiTurnState::Unknown,
            false,
        ),
        (
            "marker alone",
            &[&[PERMISSION_MODE]],
            TuiTurnState::Unknown,
            false,
        ),
        ("metadata alone", &[&META], TuiTurnState::Unknown, false),
    ];
    for (name, parts, expected, done) in cases {
        let file = transcript(parts);
        let state = observe_claude_jsonl_turn_state(file.path());
        assert_eq!(state, expected, "{name}");
        if done {
            let len = std::fs::metadata(file.path()).unwrap().len();
            let strict = jsonl_ready_for_input(
                &ProviderKind::Claude,
                Some(RuntimeHandoffKind::ClaudeTui),
                file.path(),
                Some(len / 2),
            );
            assert_eq!(strict, Some(TuiReadyState::Ready), "{name}");
            assert!(
                jsonl_completion_scan_idle(&ProviderKind::Claude, file.path()),
                "{name}"
            );
        }
    }
    let empty = transcript(&[]);
    assert_eq!(
        observe_claude_jsonl_turn_state(empty.path()),
        TuiTurnState::Idle
    );
}

// Data-flow records and an away recap trail a finished reply; a scheduled task after it is work.
#[test]
fn a_finished_reply_stays_idle_past_its_recap_but_not_past_a_scheduled_task() {
    let data_flow = r#"{"type":"data-flow-records","records":[{"response_id":"r1"}],"v":1}"#;
    let recap = r#"{"type":"system","subtype":"away_summary","content":"recap","uuid":"s3"}"#;
    let derived = r#"{"type":"derived-from","sessions":["s0"],"v":1}"#;
    let task = r#"{"type":"system","subtype":"scheduled_task_fire","uuid":"s4"}"#;
    let compacted = [
        r#"{"type":"system","subtype":"turn_duration"}"#,
        r#"{"type":"system","subtype":"compact_boundary"}"#,
        r#"{"type":"user","isCompactSummary":true,"message":{"content":"summary"}}"#,
        r#"{"type":"system","subtype":"informational","content":"\"idleCompaction\": false"}"#,
        task,
    ];
    for (tail, idle) in [
        (&[data_flow, derived][..], true),
        (&[data_flow, recap], true),
        (&[recap, task], false),
        (&compacted, false),
    ] {
        let file = transcript(&[&[PROMPT, END_TURN], tail]);
        let state = observe_claude_jsonl_turn_state(file.path());
        assert_eq!(state == TuiTurnState::Idle, idle, "{tail:?}");
        assert!(
            idle || observe_running(file.path()) != TuiTurnState::Idle,
            "{tail:?}"
        );
    }
}

#[test]
fn a_closed_reply_survives_route_and_data_flow_metadata() {
    use TuiTurnState::{Idle, Unknown};
    let hook = r#"{"type":"attachment","attachment":{"type":"hook_success","hookEvent":"Stop"}}"#;
    let owner = r#"{"type":"session-owner","sessionId":"s1"}"#;
    let route = r#"{"type":"api-request-route","sessionId":"s1"}"#;
    let flow = r#"{"type":"data-flow-records","sessionId":"s1"}"#;
    let incomplete = r#"{"type":"data-flow-incomplete","sessionId":"s1"}"#;
    let recap = r#"{"type":"system","subtype":"away_summary"}"#;
    for (extra, expected) in [
        (&[][..], Idle),
        (&[incomplete][..], Idle),
        (&[r#"{"type":"unlisted-test-metadata"}"#][..], Idle),
        (&[r#"{"type":"api-request"}"#][..], Unknown),
    ] {
        let tail = [META[4], route, flow, recap];
        let rows = [
            &[END_TURN, hook, STOP_HOOK, TURN_DURATION],
            &META[..4],
            &[owner],
            extra,
            &tail,
        ]
        .concat();
        assert_eq!(read_both(&rows), (expected, expected), "{extra:?}");
    }
}

#[test]
fn a_resumed_stop_must_be_quiet_and_still_close_the_current_session() {
    use TuiTurnState::{Idle, Unknown, UserSubmitted};
    let summary = |session: &str, context: &[&str]| {
        serde_json::json!({"type":"system","subtype":"stop_hook_summary","sessionId":session,
            "toolUseID":"stop1","preventedContinuation":false,"hookErrors":[],
            "hookAdditionalContext":context})
        .to_string()
    };
    let stop = summary("s1", &[]);
    for (records, expected) in [
        (&[TEXT, &stop][..], (Idle, Idle)),
        (&[TEXT, &summary("s1", &["more"])][..], (Unknown, Unknown)),
        (&[TEXT, &summary("s2", &[])][..], (Unknown, Unknown)),
        (&[TEXT, &stop, PROMPT][..], (Unknown, UserSubmitted)),
    ] {
        assert_eq!(
            read_both(&[records, &META].concat()),
            expected,
            "{records:?}"
        );
    }
}

// A busy writer reads a prompt or tool result past the markers as running; no other record is.
#[test]
fn a_busy_writer_reads_only_an_owed_reply_past_session_metadata() {
    let compact = r#"{"type":"user","isCompactSummary":true,"message":{"content":"continued"}}"#;
    let running: [&[&str]; 2] = [&[TOOL_USE, RESULT, PROMPT], &[TOOL_USE, TOOL_RESULT]];
    let other: [&[&str]; 3] = [&[RESULT, LOCAL_COMMAND], &[RESULT, compact], &[INTERRUPTED]];
    let running = running.map(|records| (records, TuiTurnState::UserSubmitted));
    for (records, expected) in running
        .into_iter()
        .chain(other.map(|r| (r, TuiTurnState::Unknown)))
    {
        let file = transcript(&[records, &META]);
        assert_eq!(observe_running(file.path()), expected, "{records:?}");
    }
}

fn filler(kind: &str, bytes: usize) -> String {
    format!(r#"{{"type":"{kind}","pad":"{}"}}"#, "x".repeat(bytes))
}

fn read_both(records: &[&str]) -> (TuiTurnState, TuiTurnState) {
    let file = transcript(&[records]);
    (observe(file.path()), observe_running(file.path()))
}

// A large record never hides the turn behind it, up to 4 MiB back.
#[test]
fn a_tail_no_record_decides_is_read_further_back() {
    let large = TOOL_RESULT.replace("done", &"x".repeat(40_000));
    let rest = filler("api-request-shape", 30_000);
    let shape = filler("api-request-shape", 150_000);
    let running: [&[&str]; 2] = [
        &[TOOL_USE, &large, ATTACHMENT, &rest],
        &[PROMPT, &shape, META[0]],
    ];
    let finished: [&[&str]; 2] = [
        &[END_TURN, STOP_HOOK, TURN_DURATION, &shape, META[0]],
        &[TURN_DURATION, &filler("mode", 3 << 20), META[0]],
    ];
    let running = running.map(|records| (records, TuiTurnState::UserSubmitted));
    for (records, state) in running
        .into_iter()
        .chain(finished.map(|r| (r, TuiTurnState::Idle)))
    {
        let kinds: Vec<_> = records.iter().map(|r| &r[..r.len().min(40)]).collect();
        assert_eq!(read_both(records), (state, state), "{kinds:?}");
    }
}

#[test]
fn a_completed_reply_survives_metadata_across_the_deciding_window() {
    let deciding_bytes = TURN_STATE_TAIL_BYTES * 4;
    let snapshot = filler("file-history-snapshot", 70_000);
    let last_mode = META[2];
    let metadata_bytes =
        PERMISSION_MODE.len() + snapshot.len() + filler("mode", 0).len() + last_mode.len() + 3;
    let mode = filler(
        "mode",
        deciding_bytes as usize - metadata_bytes - END_TURN.len() / 2,
    );
    let file = transcript(&[&[END_TURN, PERMISSION_MODE, &snapshot, &mode, last_mode]]);

    let first = read_recent_jsonl_window(file.path(), TURN_STATE_TAIL_BYTES).unwrap();
    assert_eq!(first.lines, [last_mode]);
    assert!(!decides(&first));
    let deciding = read_recent_jsonl_window(file.path(), deciding_bytes).unwrap();
    assert_eq!(
        deciding.lines,
        [PERMISSION_MODE, &snapshot, &mode, last_mode]
    );
    assert!(decides(&deciding));
    assert_eq!(observe_running(file.path()), TuiTurnState::Unknown);
    assert_eq!(observe(file.path()), TuiTurnState::Idle);
}

// A marker, an open compaction or a torn record stays the answer, and so does a 4 MiB cut.
#[test]
fn a_decided_or_unreachable_tail_stays_unknown() {
    let huge = TOOL_RESULT.replace("done", &"x".repeat(4 << 20));
    let far = filler("mode", 4 << 20);
    let meta = filler("file-history-snapshot", 70_000);
    let boundary = r#"{"type":"system","subtype":"compact_boundary"}"#;
    let cases: [(&str, &[&str]); 7] = [
        ("over 4 MiB back", &[END_TURN, &far, META[0]]),
        ("cut at 4 MiB", &[TURN_DURATION, &huge, META[0]]),
        (
            "local command over a reply",
            &[END_TURN, LOCAL_COMMAND, &meta, PERMISSION_MODE],
        ),
        (
            "marker further back",
            &[TURN_DURATION, PERMISSION_MODE, &meta, META[0]],
        ),
        ("open compaction", &[TOOL_USE, &meta, boundary]),
        (
            "compaction further back",
            &[TURN_DURATION, boundary, &meta, META[0]],
        ),
        ("torn last record", &[TURN_DURATION, &meta, r#"{"ty"#]),
    ];
    for (name, records) in cases {
        let unknown = (TuiTurnState::Unknown, TuiTurnState::Unknown);
        assert_eq!(read_both(records), unknown, "{name}");
    }
}

// Claude writes its markers again after a large record; only a busy writer reads past them.
#[test]
fn a_busy_writer_reads_past_the_markers_to_the_turn_behind_a_large_record() {
    use TuiTurnState::{Idle, Streaming, Unknown, UserSubmitted};
    let large = TOOL_RESULT.replace("done", &"x".repeat(40_000));
    let rest = filler("api-request-shape", 30_000);
    let meta = filler("file-history-snapshot", 240_000);
    let cases: [(&str, &[&str], TuiTurnState); 5] = [
        ("tool result", &[TOOL_USE, &large, &rest], UserSubmitted),
        ("prompt", &[TURN_DURATION, PROMPT, &meta], UserSubmitted),
        ("running tool", &[PROMPT, TOOL_USE, &meta], Streaming),
        ("finished", &[END_TURN, TURN_DURATION, &meta], Idle),
        ("local command", &[RESULT, LOCAL_COMMAND, &meta], Unknown),
    ];
    for (name, records, running) in cases {
        let file = transcript(&[records, &META]);
        assert_eq!(observe_running(file.path()), running, "{name}");
        let expected = if name == "finished" {
            TuiTurnState::Idle
        } else {
            Unknown
        };
        assert_eq!(observe(file.path()), expected, "{name}");
    }
}

// The line before the 64 KiB window is not UTF-8, so any wider read fails and answers Unknown.
#[test]
fn a_decisive_record_in_the_first_window_is_answered_from_those_bytes() {
    for (record, expected) in [
        (TURN_DURATION, TuiTurnState::Idle),
        (PROMPT, TuiTurnState::UserSubmitted),
        (TOOL_USE, TuiTurnState::Streaming),
    ] {
        let used = filler("mode", 0).len() + record.len() + 2;
        let tail = format!("\n{record}\n{}", filler("mode", 64 * 1024 - used));
        assert_eq!(tail.len(), 64 * 1024);
        let file = transcript(&[]);
        std::fs::write(file.path(), [&b"\n\xff"[..], tail.as_bytes()].concat()).unwrap();
        let read = (observe(file.path()), observe_running(file.path()));
        assert_eq!(read, (expected, expected), "{record}");
    }
}

#[test]
fn classified_records_keep_user_tool_and_terminal_evidence_separate() {
    use TuiTurnState::{Idle, Streaming, Unknown, UserSubmitted};
    use serde_json::json;

    let mixed = json!({"type":"user","uuid":"mixed","message":{"role":"user","content":[
        {"type":"text","text":"still working"}, {"type":"tool_result","tool_use_id":"toolu_1"}
    ]}})
    .to_string();
    let meta = json!({"type":"user","isMeta":true,"origin":{"kind":"task-notification"},"message":{"content":"ready"}}).to_string();
    let sidechain = TURN_DURATION.replace("\"type\"", "\"isSidechain\":true,\"type\"");
    let compact = PROMPT.replace("\"type\"", "\"isCompactSummary\":true,\"type\"");
    let tool_end = TOOL_USE.replace(
        "\"stop_reason\":\"tool_use\"",
        "\"stop_reason\":\"end_turn\"",
    );
    for (wire, state, prompt, completed, metadata) in [
        (PROMPT, Some(UserSubmitted), true, false, false),
        (TOOL_RESULT, Some(UserSubmitted), false, false, false),
        (&mixed, Some(UserSubmitted), false, false, false),
        (&meta, Some(UserSubmitted), false, false, false),
        (&compact, Some(UserSubmitted), false, false, false),
        (TOOL_USE, Some(Streaming), false, false, false),
        (&tool_end, Some(Streaming), false, false, false),
        (END_TURN, Some(Streaming), false, true, false),
        (INTERRUPTED, Some(Idle), false, false, false),
        (&sidechain, None, false, false, false),
        (PERMISSION_MODE, Some(Unknown), false, false, true),
        (META[2], None, false, false, true),
    ] {
        let value = serde_json::from_str(wire).unwrap();
        let row = ClaudeRecord::new(&value);
        assert_eq!(row.turn_state(), state, "{wire}");
        assert_eq!(row.root_prompt(), prompt, "{wire}");
        assert_eq!(row.completed_reply(), completed, "{wire}");
        assert_eq!(row.idle_metadata(), metadata, "{wire}");
    }

    let file = transcript(&[&[END_TURN, &meta, TOOL_RESULT, PERMISSION_MODE]]);
    assert!(native_notification_turn_open(file.path()));
    let file = transcript(&[&[END_TURN, &meta, TOOL_RESULT, PROMPT, PERMISSION_MODE]]);
    assert!(!native_notification_turn_open(file.path()));
}

#[test]
fn prompt_extractors_keep_role_checks_and_scheduled_meta_exception() {
    use crate::services::tui_prompt_dedupe::{
        extract_claude_transcript_user_prompt, extract_claude_writer_input_with_entry_id,
    };
    use serde_json::json;

    let mut row: Value = serde_json::from_str(PROMPT).unwrap();
    row["message"]["role"] = json!("assistant");
    assert!(extract_claude_transcript_user_prompt(&row).is_none());
    assert!(extract_claude_writer_input_with_entry_id(&row).is_none());

    row["message"]["role"] = Value::Null;
    assert!(extract_claude_transcript_user_prompt(&row).is_some());
    assert!(
        !extract_claude_writer_input_with_entry_id(&row)
            .unwrap()
            .scheduled
    );
    row["isMeta"] = json!(true);
    row["scheduledTaskId"] = json!("fixture");
    assert!(extract_claude_transcript_user_prompt(&row).is_none());
    assert!(
        extract_claude_writer_input_with_entry_id(&row)
            .unwrap()
            .scheduled
    );
    row["isCompactSummary"] = json!(true);
    assert!(extract_claude_writer_input_with_entry_id(&row).is_none());
}

#[test]
fn provider_drift_suffix_preserves_only_completed_turns() {
    use TuiTurnState::{Idle, Streaming, Unknown, UserSubmitted};
    let suffix: Vec<_> =
        include_str!("../../../tests/fixtures/claude_closed_bookkeeping_suffix.jsonl")
            .lines()
            .collect();
    let read = |prefix: &[&str], tail: &[&str]| read_both(&[prefix, tail].concat());
    assert_eq!(read(&[END_TURN], &suffix), (Idle, Idle));
    let unknown_system = r#"{"type":"system","subtype":"future-bookkeeping"}"#;
    assert_eq!(read(&[END_TURN, unknown_system], &suffix), (Idle, Idle));
    let metadata = &suffix[1..];
    assert_eq!(read(&[], metadata), (Unknown, Unknown));
    assert_eq!(read(&[END_TURN], metadata), (Idle, Unknown));
    let old = [&[END_TURN], suffix.as_slice()].concat();
    for (opener, expected) in [
        (PROMPT, (Unknown, UserSubmitted)),
        (TEXT, (Unknown, Unknown)),
        (TOOL_USE, (Streaming, Streaming)),
        (TOOL_RESULT, (Unknown, UserSubmitted)),
        (r#"{"type":"api-request"}"#, (Unknown, Unknown)),
    ] {
        let rows = [old.as_slice(), &[opener], metadata].concat();
        assert_eq!(read_both(&rows), expected, "{opener}");
    }
}
