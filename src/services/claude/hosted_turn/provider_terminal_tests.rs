use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
use std::sync::mpsc;

const ASSISTANT: &str =
    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"partial"}]}}"#;
const INTERRUPT: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#;
const RESULT: &str = r#"{"type":"result","subtype":"success","result":"answer"}"#;
const PROMPT: &str = r#"{"type":"user","message":{"role":"user","content":"question"}}"#;
const TURN_END: &str = r#"{"type":"system","subtype":"turn_duration","durationMs":10}"#;

#[test]
fn session_start_cancellation_is_not_a_launch_timeout() {
    let token = CancelToken::new();
    let check = |left| check_session_start_wait(Some(&token), left, || "launch timeout".into());
    assert_eq!(check(SESSION_START_WAIT), Ok(()));
    assert_eq!(check(Duration::ZERO), Err("launch timeout".into()));
    token.publish_cancel_if_source_absent("/clear");
    for left in [SESSION_START_WAIT, Duration::ZERO] {
        assert_eq!(
            check_session_start_wait(Some(&token), left, || panic!("cancel is not a timeout")),
            Err("hosted launch session_start: hosted turn: cancelled while waiting for Claude SessionStart (/clear)".into())
        );
    }
}

fn hosted_token() -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "hash".into(),
        channel_id: "1".into(),
        logical_key: "AgentDesk-claude-hosted-terminal".into(),
        owner_node: "node".into(),
        runtime_root: "/tmp".into(),
    };
    token.prepare_hosted_interrupt(ProviderKind::Claude, &owner);
    token
}

fn read(
    path: &Path,
    lines: &[&str],
    token: &Arc<CancelToken>,
) -> (Vec<StreamMessage>, Option<ClaudeTurnTerminal>) {
    let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(path, &body).unwrap();
    let (tx, rx) = mpsc::channel();
    let terminal =
        read_to_provider_terminal(path.to_str().unwrap(), 0, &tx, token, |(offset, _)| {
            assert_eq!(offset, body.len() as u64);
            Some(String::new())
        })
        .unwrap();
    (rx.try_iter().collect(), terminal)
}

fn record_end(lines: &[&str]) -> u64 {
    lines.iter().map(|line| line.len() as u64 + 1).sum()
}

#[test]
fn a_hosted_claude_turn_ends_only_on_its_own_transcript_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let token = hosted_token();
    let missing = Arc::new(CancelToken::new());
    let path = dir.path().join("unowned.jsonl");
    std::fs::write(&path, format!("{PROMPT}\n{ASSISTANT}\n{RESULT}\n")).unwrap();
    let (tx, rx) = mpsc::channel();
    let rejected = read_to_provider_terminal(path.to_str().unwrap(), 0, &tx, &missing, |_| {
        panic!("an unowned reader must not consult provider output")
    });
    assert_eq!(rejected, Err(NO_SETTLEMENT_STATE.into()));
    assert!(rx.try_iter().next().is_none());
    let path = dir.path().join("interrupted.jsonl");
    let next = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"next turn"}]}}"#;
    let turn = [PROMPT, ASSISTANT, INTERRUPT];
    let lines = [&turn[..], &[next]].concat();
    let (frames, terminal) = read(&path, &lines, &token);
    let terminal = terminal.expect("the interrupt ends the turn");
    assert_eq!(terminal.kind, NativeTerminalKind::Aborted);
    assert_eq!(terminal.end, record_end(&turn));
    let meta = std::fs::metadata(&path).unwrap();
    use std::os::unix::fs::MetadataExt;
    assert_eq!(terminal.file, (meta.dev(), meta.ino()));
    for frame in &frames {
        match frame {
            StreamMessage::OutputOffset { offset } => assert!(*offset <= terminal.end, "{frame:?}"),
            StreamMessage::Done { .. }
            | StreamMessage::ClaudeTuiTerminalDone { .. }
            | StreamMessage::Error { .. } => panic!("the read sends no terminal: {frame:?}"),
            _ => {}
        }
    }

    for (name, last, result) in [("result", RESULT, "answer"), ("duration", TURN_END, "")] {
        let path = dir.path().join(format!("{name}.jsonl"));
        let terminal = read(&path, &[PROMPT, ASSISTANT, last], &token).1;
        let terminal = terminal.expect("a completion ends the turn");
        assert_eq!(terminal.kind, NativeTerminalKind::Completed, "{name}");
        assert_eq!(terminal.result, result, "{name}");
    }

    let path = dir.path().join("previous.jsonl");
    let previous = [ASSISTANT, INTERRUPT, RESULT, TURN_END, PROMPT, ASSISTANT];
    let (_, terminal) = read(&path, &previous, &token);
    assert!(terminal.is_none(), "an earlier turn's tail ends nothing");
    let path = dir.path().join("running.jsonl");
    let (frames, terminal) = read(&path, &[PROMPT, ASSISTANT], &token);
    assert!(terminal.is_none(), "a dead pane is no terminal: {frames:?}");
}

type TerminalCoordinates = (u64, NativeTerminalKind, u64);

fn read_and_replay(
    path: &Path,
    lines: &[serde_json::Value],
) -> (Option<TerminalCoordinates>, Option<TerminalCoordinates>) {
    let input = chrono::Utc::now();
    let stamp = (input + chrono::Duration::seconds(1)).to_rfc3339();
    let stamped: Vec<String> = lines
        .iter()
        .map(|line| {
            let mut line = line.clone();
            line["timestamp"] = stamp.clone().into();
            line.to_string()
        })
        .collect();
    let stamped: Vec<&str> = stamped.iter().map(String::as_str).collect();
    let (_, terminal) = read(path, &stamped, &hosted_token());
    let mut file = std::fs::File::open(path).unwrap();
    let len = file.metadata().unwrap().len();
    let replayed = replay_hosted_turn(&mut file, input, len);
    (terminal.map(|t| (t.start, t.kind, t.end)), replayed)
}

#[test]
fn a_compact_summary_neither_starts_nor_splits_a_hosted_claude_turn() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let prompt = json!({"type": "user", "message": {"role": "user", "content": "실제 입력"}});
    let reply = |text: &str| json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}});
    let boundary = json!({"type": "system", "subtype": "compact_boundary"});
    let summary = |flag: serde_json::Value| {
        json!({"type": "user", "isCompactSummary": flag, "isVisibleInTranscriptOnly": true,
            "message": {"role": "user", "content": "요약 본문"}})
    };
    let parse = |line: &str| serde_json::from_str::<serde_json::Value>(line).unwrap();
    let compacted = |last: &str| {
        let head = [prompt.clone(), reply("BEFORE"), boundary.clone()];
        let tail = [summary(json!(true)), reply("AFTER"), parse(last)];
        [&head[..], &tail[..]].concat()
    };
    for (name, last, kind) in [
        ("completed", TURN_END, NativeTerminalKind::Completed),
        ("aborted", INTERRUPT, NativeTerminalKind::Aborted),
    ] {
        let lines = [compacted(last), vec![reply("NEXT")]].concat();
        let path = dir.path().join(format!("{name}.jsonl"));
        let (read, replayed) = read_and_replay(&path, &lines);
        let body = std::fs::read_to_string(&path).unwrap();
        let end = body.trim_end().rfind('\n').unwrap() as u64 + 1;
        assert_eq!(read, Some((0, kind, end)), "{name}");
        assert_eq!(replayed, Some((0, kind, end)), "{name}");
    }

    let mut refused = Vec::new();
    for flag in [None, Some(json!(false)), Some(json!("true"))] {
        let mut second = prompt.clone();
        if let Some(flag) = flag.clone() {
            second["isCompactSummary"] = flag;
        }
        refused.push((
            format!("{flag:?}"),
            vec![
                prompt.clone(),
                reply("BEFORE"),
                second,
                reply("AFTER"),
                parse(TURN_END),
            ],
        ));
    }
    let orphan = vec![
        boundary,
        summary(json!(true)),
        reply("AFTER"),
        parse(TURN_END),
    ];
    refused.push(("summary without its own prompt".into(), orphan));
    for (n, (name, lines)) in refused.into_iter().enumerate() {
        let path = dir.path().join(format!("refused-{n}.jsonl"));
        assert_eq!(read_and_replay(&path, &lines), (None, None), "{name}");
    }
}

#[test]
fn a_task_notification_turn_never_settles_a_hosted_claude_input() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let parse = |line: &str| serde_json::from_str::<serde_json::Value>(line).unwrap();
    let reply = |text: &str| json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}});
    let refusal = |target: &str| {
        json!({"type":"system","subtype":"model_refusal_no_fallback","uuid":"stop",
            "refusedUserMessageUuid":target})
    };
    let own = || {
        let prompt =
            json!({"type":"user","uuid":"own","message":{"role":"user","content":"실제 입력"}});
        vec![prompt, reply("own answer"), parse(TURN_END)]
    };
    let mut wrong = Vec::new();
    for meta in [false, true] {
        let mut notice = json!({"type":"user","uuid":"note","origin":{"kind":"task-notification"},
            "message":{"role":"user","content":"<task-notification>done</task-notification>"}});
        if meta {
            notice["isMeta"] = json!(true);
        }
        let refused = vec![notice.clone(), refusal("note")];
        let completed = vec![notice.clone(), reply("task answer"), parse(TURN_END)];
        for (name, turn) in [("refused", refused), ("completed", completed)] {
            let path = dir.path().join(format!("{name}-{meta}.jsonl"));
            let alone = read_and_replay(&path, &turn);
            if alone != (None, None) {
                wrong.push(format!("{name} meta={meta} alone: {alone:?}"));
            }
            let lines = [turn, own()].concat();
            let read = read_and_replay(&path, &lines);
            let len = std::fs::metadata(&path).unwrap().len();
            let expected = Some((0, NativeTerminalKind::Completed, len));
            if read != (expected, expected) {
                wrong.push(format!(
                    "{name} meta={meta} then the waiting input: {read:?}"
                ));
            }
            let (tx, rx) = mpsc::channel();
            read_to_provider_terminal(path.to_str().unwrap(), 0, &tx, &hosted_token(), |_| {
                Some(String::new())
            })
            .unwrap();
            let output: Vec<_> = rx
                .try_iter()
                .filter_map(|frame| match frame {
                    StreamMessage::Text { content } => Some(content),
                    StreamMessage::ToolUse { .. } => panic!("unexpected tool output"),
                    _ => None,
                })
                .collect();
            if output != ["own answer"] {
                wrong.push(format!("{name} meta={meta} output: {output:?}"));
            }
        }
        let rows = [
            own()[0].clone(),
            notice.clone(),
            refusal("own"),
            reply("task answer"),
            parse(TURN_END),
        ];
        let path = dir.path().join(format!("own-refused-{meta}.jsonl"));
        let (live, replay) = read_and_replay(&path, &rows);
        for result in [live, replay] {
            assert_eq!(
                result.map(|(_, kind, _)| kind),
                Some(NativeTerminalKind::Aborted),
                "meta={meta}"
            );
        }
        let mut during = own();
        during.splice(1..1, [notice, refusal("note")]);
        let path = dir.path().join(format!("during-{meta}.jsonl"));
        let read = read_and_replay(&path, &during);
        let expected = Some((
            0,
            NativeTerminalKind::Completed,
            std::fs::metadata(&path).unwrap().len(),
        ));
        if read != (expected, expected) {
            wrong.push(format!(
                "notice inside the input's turn meta={meta}: {read:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_task_notification_answer_never_completes_an_unanswered_hosted_input() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let parse = |line: &str| serde_json::from_str::<serde_json::Value>(line).unwrap();
    let own = json!({"type":"user","uuid":"own","message":{"role":"user","content":"실제 입력"}});
    let note = json!({"type":"user","uuid":"note","origin":{"kind":"task-notification"},
        "message":{"role":"user","content":"<task-notification>done</task-notification>"}});
    let path = dir.path().join("api-refused-notification.jsonl");
    let refusal = json!({"type":"assistant","isApiErrorMessage":true,
        "message":{"stop_reason":"refusal","content":[{"type":"text","text":"blocked"}]}});
    let rows = [
        own.clone(),
        note.clone(),
        refusal,
        parse(ASSISTANT),
        parse(TURN_END),
    ];
    let read = read_and_replay(&path, &rows);
    let completed = Some((
        0,
        NativeTerminalKind::Completed,
        std::fs::metadata(&path).unwrap().len(),
    ));
    assert_eq!(read, (completed, completed));

    let path = dir.path().join("unanswered.jsonl");
    let rows = [own.clone(), note.clone(), parse(ASSISTANT), parse(TURN_END)];
    assert_eq!(read_and_replay(&path, &rows), (None, None));
    let path = dir.path().join("answered.jsonl");
    let rows = [
        own,
        parse(ASSISTANT),
        note,
        parse(ASSISTANT),
        parse(TURN_END),
    ];
    let (live, replay) = read_and_replay(&path, &rows);
    let end = std::fs::metadata(&path).unwrap().len();
    let completed = Some((0, NativeTerminalKind::Completed, end));
    assert_eq!((live, replay), (completed, completed));
}

#[test]
fn claude_replay_requires_the_sampled_extent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turn.jsonl");
    let submitted = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .to_utc();
    let mut prompt: serde_json::Value = serde_json::from_str(PROMPT).unwrap();
    prompt["timestamp"] = "2026-01-01T00:00:00Z".into();
    let body = format!("{prompt}\n{ASSISTANT}\n{RESULT}");
    std::fs::write(&path, &body).unwrap();
    let mut file = std::fs::File::open(&path).unwrap();
    let len = body.len() as u64;

    assert_eq!(
        replay_hosted_turn(&mut file, submitted, len),
        Some((0, NativeTerminalKind::Completed, len))
    );
    assert_eq!(replay_hosted_turn(&mut file, submitted, len + 1), None);
    assert_eq!(
        ended_turn(&mut file, submitted, len),
        Ok(EndedTurn::Terminal)
    );
}

#[test]
fn hosted_claude_transcript_only_completion_preserves_text_and_terminal_boundary() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("transcript-only.jsonl");
    let token = hosted_token();
    let turn = [PROMPT, ASSISTANT, RESULT];
    let later =
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"outside turn"}]}}"#;
    let (frames, terminal) = read(&path, &[PROMPT, ASSISTANT, RESULT, later], &token);
    let terminal = terminal.expect("the complete transcript closes without a hook");
    assert_eq!(terminal.kind, NativeTerminalKind::Completed);
    assert_eq!(terminal.result, "answer");
    assert_eq!(terminal.end, record_end(&turn));
    let emitted = format!("{frames:?}");
    assert!(emitted.contains("partial"));
    assert!(!emitted.contains("outside turn"));
}

#[test]
fn native_reader_never_replays_previous_terminal_or_text_on_fresh_or_reused_source() {
    use crate::services::provider::cancel_token_claude_interrupt::HostedTurnStart;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("same-source.jsonl");
    let earlier = ["user", "assistant", "result"].map(|kind| {
        let mut row: serde_json::Value = serde_json::from_str(match kind {
            "user" => PROMPT,
            "assistant" => ASSISTANT,
            _ => RESULT,
        })
        .unwrap();
        row["timestamp"] = "2026-01-02T00:00:00Z".into();
        if kind == "assistant" {
            row["message"]["content"][0]["text"] = "previous-content".into();
        }
        row.to_string()
    });
    let previous = earlier.join("\n") + "\n";
    let at = chrono::DateTime::parse_from_rfc3339("2026-01-02T00:00:01Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    for reused in [false, true] {
        std::fs::write(&path, &previous).unwrap();
        let token = hosted_token();
        if reused {
            let state = token.hosted_interrupt_state().unwrap();
            assert!(state.record_turn_start(HostedTurnStart::at_end_of(
                "new-owner",
                &path,
                Some(at)
            )));
        }
        let mut body = previous.clone();
        for raw in [PROMPT, ASSISTANT, RESULT] {
            let mut row: serde_json::Value = serde_json::from_str(raw).unwrap();
            row["timestamp"] = at.to_rfc3339().into();
            body.push_str(&row.to_string());
            body.push('\n');
        }
        std::fs::write(&path, &body).unwrap();
        let start = if reused { 0 } else { previous.len() as u64 };
        let (send, receive) = mpsc::channel();
        let terminal =
            read_to_provider_terminal(path.to_str().unwrap(), start, &send, &token, |_| None)
                .unwrap()
                .expect("only the current terminal may close the turn");
        assert_eq!(terminal.end, body.len() as u64);
        assert_eq!(terminal.kind, NativeTerminalKind::Completed);
        let frames: Vec<_> = receive.try_iter().collect();
        assert!(frames.iter().any(|frame| matches!(frame,
            StreamMessage::Text { content } if content == "partial")));
        assert!(!frames.iter().any(|frame| matches!(frame,
            StreamMessage::Text { content } if content.contains("previous-content"))));
    }
}

#[test]
fn read_output_file_until_result_buffers_split_jsonl_line() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("split.jsonl");
    let token = hosted_token();
    let assistant =
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hello world"}]}}"#;
    let split = assistant.find("lo world").unwrap();
    let prefix = format!("\n{PROMPT}\n{}", &assistant[..split]);
    let suffix = format!("{}\n{RESULT}\n", &assistant[split..]);
    std::fs::write(&path, &prefix).unwrap();
    let (tx, rx) = mpsc::channel();
    let reader_path = path.clone();
    let reader = std::thread::spawn(move || {
        read_to_provider_terminal(reader_path.to_str().unwrap(), 1, &tx, &token, |_| None)
    });
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(50)),
        Ok(StreamMessage::OutputOffset { offset: 1 })
    ));
    assert!(rx.try_recv().is_err());
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(suffix.as_bytes())
        .unwrap();
    let terminal = reader
        .join()
        .unwrap()
        .unwrap()
        .expect("the completed line ends this turn");
    assert_eq!(terminal.end, (prefix.len() + suffix.len()) as u64);
    assert_eq!(terminal.kind, NativeTerminalKind::Completed);
    assert_eq!(terminal.result, "answer");
    let frames: Vec<_> = rx.try_iter().collect();
    let texts: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame {
            StreamMessage::Text { content } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["hello world"]);
}

#[test]
fn incident_shape_transcript_harvests_text_and_done() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incident.jsonl");
    let turn = [
        r#"{"type":"user","timestamp":"2026-06-10T01:34:29.797Z","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#,
        r#"{"type":"attachment","attachment":{"kind":"queued-prompt"}}"#,
        r#"{"type":"assistant","timestamp":"2026-06-10T01:34:35.000Z","message":{"content":[{"type":"thinking","thinking":"considering"}]}}"#,
        r#"{"type":"assistant","timestamp":"2026-06-10T01:34:39.943Z","message":{"model":"claude-x","content":[{"type":"text","text":"Hello! How can I help you today?"}],"usage":{"input_tokens":10,"output_tokens":9}}}"#,
        r#"{"type":"attachment","attachment":{"kind":"hook_success"}}"#,
        r#"{"type":"system","subtype":"stop_hook_summary","timestamp":"2026-06-10T01:34:40.095Z","session_id":"297e6f2f-test"}"#,
    ];
    let trailing = [
        r#"{"type":"system","subtype":"turn_duration","durationMs":10298}"#,
        r#"{"type":"last-prompt","prompt":"hi"}"#,
        r#"{"type":"ai-title","title":"greeting"}"#,
        r#"{"type":"mode","mode":"default"}"#,
        r#"{"type":"permission-mode","mode":"default"}"#,
    ];
    let (frames, terminal) = read(&path, &[&turn[..], &trailing].concat(), &hosted_token());
    let terminal = terminal.expect("stop_hook_summary completes the exact submitted turn");
    assert_eq!(terminal.kind, NativeTerminalKind::Completed);
    assert_eq!(terminal.end, record_end(&turn));
    assert_eq!(terminal.session_id.as_deref(), Some("297e6f2f-test"));
    let bodies: Vec<_> = frames
        .iter()
        .filter_map(|frame| match frame {
            StreamMessage::Text { content } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(bodies.last(), Some(&"Hello! How can I help you today?"));
    assert!(frames.iter().all(|frame| !matches!(
        frame,
        StreamMessage::Done { .. } | StreamMessage::ClaudeTuiTerminalDone { .. }
    )));
}

#[test]
fn tool_use_only_turn_forwards_messages_without_text_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tool-only.jsonl");
    let turn = [
        PROMPT,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu-1","name":"Read","input":{}}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu-1","content":"ok"}]}}"#,
        r#"{"type":"result","subtype":"success","result":"","session_id":"sess-tool"}"#,
    ];
    let (frames, terminal) = read(&path, &turn, &hosted_token());
    let terminal = terminal.expect("the own tool-only turn completes");
    assert_eq!(terminal.kind, NativeTerminalKind::Completed);
    assert_eq!(terminal.end, record_end(&turn));
    assert_eq!(terminal.session_id.as_deref(), Some("sess-tool"));
    assert!(frames.iter().any(|frame| matches!(frame, StreamMessage::ToolUse { tool_use_id, .. } if tool_use_id.as_deref() == Some("tu-1"))));
    assert!(frames.iter().any(|frame| matches!(frame, StreamMessage::ToolResult { tool_use_id, .. } if tool_use_id.as_deref() == Some("tu-1"))));
    assert!(
        frames
            .iter()
            .all(|frame| !matches!(frame, StreamMessage::Text { .. }))
    );
}

#[test]
fn done_only_window_never_settles_without_a_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("done-only.jsonl");
    let marker = r#"{"type":"system","subtype":"stop_hook_summary","session_id":"sess-done"}"#;
    let (frames, terminal) = read(&path, &[marker], &hosted_token());
    assert!(
        terminal.is_none(),
        "an unowned marker cannot complete a turn"
    );
    assert!(frames.iter().all(|frame| !matches!(
        frame,
        StreamMessage::Text { .. }
            | StreamMessage::Done { .. }
            | StreamMessage::ClaudeTuiTerminalDone { .. }
    )));
    let turn = [PROMPT, marker];
    let (frames, terminal) = read(&path, &turn, &hosted_token());
    let terminal = terminal.expect("an own prompt may end without assistant text");
    assert_eq!(terminal.kind, NativeTerminalKind::Completed);
    assert_eq!(terminal.end, record_end(&turn));
    assert_eq!(terminal.session_id.as_deref(), Some("sess-done"));
    assert!(frames.iter().all(|frame| !matches!(
        frame,
        StreamMessage::Text { .. } | StreamMessage::Done { .. }
    )));
}
