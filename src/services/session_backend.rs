use crate::db::turns::TurnTokenUsage;
use crate::services::agent_protocol::{
    StreamMessage, TaskNotificationKind, status_events_from_workflow_json,
};
use crate::services::process::ProcessIdentity;
use crate::services::provider::{CancelToken, ReadOutputResult, SessionProbe};
use serde_json::Value;
use std::collections::HashMap;
#[cfg(unix)]
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOutputFailure {
    pub error: String,
    pub last_offset: u64,
    /// The opened source can no longer be verified; pathname fallback is unsafe.
    pub source_changed: bool,
}

impl ReadOutputFailure {
    pub fn new(error: impl Into<String>, last_offset: u64, source_changed: bool) -> Self {
        Self {
            error: error.into(),
            last_offset,
            source_changed,
        }
    }

    pub fn recover_followup(
        self,
        fallback: impl FnOnce(Self) -> Result<crate::services::provider::FollowupResult, String>,
    ) -> Result<crate::services::provider::FollowupResult, String> {
        if self.source_changed {
            return Ok(crate::services::provider::FollowupResult::RecreateSession {
                error: self.error,
            });
        }
        fallback(self)
    }
}

#[cfg(any(test, feature = "test-support"))]
mod process_fixture {
    use super::*;
    use std::sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    pub enum SessionHandle {
        TestProcess { pid: u32, alive: Arc<AtomicBool> },
    }

    static FIXTURES: LazyLock<Mutex<HashMap<String, SessionHandle>>> =
        LazyLock::new(Default::default);

    pub fn insert_process_session(name: impl Into<String>, handle: SessionHandle) {
        FIXTURES.lock().unwrap().insert(name.into(), handle);
    }

    pub fn remove_process_session(name: &str) -> Option<SessionHandle> {
        FIXTURES.lock().unwrap().remove(name)
    }

    pub fn terminate_process_handle(SessionHandle::TestProcess { alive, .. }: SessionHandle) {
        alive.store(false, Ordering::SeqCst);
    }

    pub(super) fn registered_process(name: &str) -> Option<(u32, bool)> {
        let fixtures = FIXTURES.lock().unwrap();
        let SessionHandle::TestProcess { pid, alive } = fixtures.get(name)?;
        Some((*pid, alive.load(Ordering::SeqCst)))
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use process_fixture::{
    SessionHandle, insert_process_session, remove_process_session, terminate_process_handle,
};

fn registered_process(_name: &str) -> Option<(u32, bool)> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(process) = process_fixture::registered_process(_name) {
        return Some(process);
    }
    None
}

pub fn process_session_pid(name: &str) -> Option<u32> {
    registered_process(name).map(|(pid, _)| pid)
}

pub fn process_session_is_alive(name: &str) -> bool {
    registered_process(name).is_some_and(|(_, alive)| alive)
}

/// The children of `wrapper_pid` that lead a process group of their own, with their
/// identities: the provider CLIs a process-backend wrapper starts outside its group.
#[cfg(unix)]
pub(crate) fn owned_cli_groups(wrapper_pid: u32) -> Vec<(u32, ProcessIdentity)> {
    let Ok(output) = Command::new("ps").args(["-axo", "pid=,ppid="]).output() else {
        return Vec::new();
    };
    let leads_group = |pid: u32| {
        #[allow(unsafe_code)]
        let pgid = unsafe { libc::getpgid(pid as libc::pid_t) };
        pgid == pid as libc::pid_t
    };
    let rows = String::from_utf8_lossy(&output.stdout).into_owned();
    rows.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().map(str::parse::<u32>);
            Some((fields.next()?.ok()?, fields.next()?.ok()?))
        })
        .filter(|&(pid, ppid)| ppid == wrapper_pid && leads_group(pid))
        .map(|(pid, _)| (pid, ProcessIdentity::capture(pid)))
        .collect()
}

#[cfg(not(unix))]
pub(crate) fn owned_cli_groups(_wrapper_pid: u32) -> Vec<(u32, ProcessIdentity)> {
    Vec::new()
}

pub fn mark_process_sessions_stopped_by_pid(_pid: u32) -> Vec<String> {
    Vec::new()
}

pub fn process_session_probe(session_name: &str) -> SessionProbe {
    let session_name = session_name.to_string();
    SessionProbe::process(move || process_session_is_alive(&session_name))
}

/// #3405: stream-line state machine cluster — `StreamLineState`/`TaskStartInfo`,
/// `process_stream_line`, and the synchronous envelope parsers — split verbatim
/// into the `stream_line` child. Re-exported below so every existing
/// `crate::services::session_backend::X` path keeps resolving unchanged.
#[path = "session_backend/stream_line.rs"]
mod stream_line;
pub use stream_line::{StreamLineState, parse_assistant_extra_tool_uses, process_stream_line};
pub use stream_line::{
    classify_task_notification_kind, emit_status_events_from_stream_json, observe_stream_context,
    parse_stream_message_with_state, process_claude_transcript_line,
};

/// #3405: terminal-usage adoption (#3344 provenance/magnitude gate) plus the
/// analytics re-parser entry points, split verbatim into the `terminal_usage`
/// child. Re-exported below to preserve the public surface; the two children
/// reach each other (`process_stream_line` ↔ `adopt_terminal_result_usage`)
/// through these root re-exports via their `use super::*`.
#[path = "session_backend/terminal_usage.rs"]
mod terminal_usage;
pub use terminal_usage::{
    adopt_terminal_result_usage, extract_turn_analytics_from_output,
    extract_turn_analytics_from_output_range,
};

/// #3281 observability-only summary of what one transcript read forwarded to
/// the bridge (status telemetry and `Done` terminators are NOT counted):
/// `forwarded_messages == 0` on a `Completed` read means a zero-harvest
/// transcript window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadHarvestStats {
    pub forwarded_messages: u64,
    pub assistant_text_bytes: u64,
    /// A terminal result decoded from source, excluding synthesized idle Done.
    pub decoded_terminal: bool,
    /// Identity of the file actually opened by the polling reader.
    pub source_file: Option<crate::services::cluster::stream_relay::SourceFileIdentity>,
}

pub fn read_output_file_until_result(
    output_path: &str,
    start_offset: u64,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    probe: SessionProbe,
) -> Result<ReadOutputResult, String> {
    read_output_file_until_result_tracked(output_path, start_offset, sender, cancel_token, probe)
        .map_err(|failure| failure.error)
}

pub fn read_output_file_until_result_tracked(
    output_path: &str,
    start_offset: u64,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    probe: SessionProbe,
) -> Result<ReadOutputResult, ReadOutputFailure> {
    read_output_file_until_result_with_harvest(
        output_path,
        start_offset,
        sender,
        cancel_token,
        probe,
    )
    .map(|(result, _stats)| result)
}

/// #3281: full reader that also returns the harvest counters (truthful TUI
/// producer-exit `lines=` logging).
pub fn read_output_file_until_result_with_harvest(
    output_path: &str,
    start_offset: u64,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    probe: SessionProbe,
) -> Result<(ReadOutputResult, ReadHarvestStats), ReadOutputFailure> {
    read_output_file_until_result_using(
        output_path,
        start_offset,
        sender,
        cancel_token,
        probe,
        process_stream_line,
    )
}

/// Reads native Claude TUI bodies through the same file, terminal and offset machinery.
#[cfg(unix)]
pub fn read_claude_tui_output_file_until_result_with_harvest(
    output_path: &str,
    start_offset: u64,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    probe: SessionProbe,
) -> Result<(ReadOutputResult, ReadHarvestStats), ReadOutputFailure> {
    let native = cancel_token.clone();
    read_output_file_until_result_using(
        output_path,
        start_offset,
        sender,
        cancel_token,
        probe,
        // `o_delivery_manifest::BodyComposer` replays bridge bodies with this same parser.
        move |line, state_sender, state| {
            if let Some(token) = &native {
                let _ = token.native_stop.observe_native_input();
            }
            process_claude_transcript_line(line, state_sender, state)
        },
    )
}

fn read_output_file_until_result_using(
    output_path: &str,
    start_offset: u64,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    probe: SessionProbe,
    mut process_line: impl FnMut(&str, &Sender<StreamMessage>, &mut StreamLineState) -> bool,
) -> Result<(ReadOutputResult, ReadHarvestStats), ReadOutputFailure> {
    let mut state = StreamLineState::new();
    let SessionProbe {
        is_alive,
        is_ready_for_input,
    } = probe;
    let offset_sender = sender.clone();
    let line_sender = sender.clone();
    let synthetic_sender = sender.clone();
    let error_sender = sender.clone();

    let mut source_file = None;
    let result = crate::services::provider::poll_output_file_until_result(
        output_path,
        start_offset,
        cancel_token,
        &mut state,
        move || is_alive(),
        move || is_ready_for_input(),
        move |offset| {
            let _ = offset_sender.send(StreamMessage::OutputOffset { offset });
        },
        move |line, state| process_line(line, &line_sender, state),
        |state| state.final_result.is_some(),
        move |state| {
            synthetic_sender
                .send(StreamMessage::Done {
                    result: String::new(),
                    session_id: state.last_session_id.clone(),
                })
                .is_ok()
        },
        move |state| {
            if let Some((message, stdout_raw)) = &state.stdout_error {
                let _ = error_sender.send(StreamMessage::Error {
                    message: message.clone(),
                    stdout: stdout_raw.clone(),
                    stderr: String::new(),
                    exit_code: None,
                });
            }
        },
        |file| {
            source_file = Some(
                crate::services::cluster::stream_relay::SourceFileIdentity::from_open_file(file),
            );
        },
    );

    let stats = ReadHarvestStats {
        forwarded_messages: state.forwarded_message_count,
        assistant_text_bytes: state.forwarded_assistant_text_bytes,
        decoded_terminal: state.final_result.is_some(),
        source_file,
    };
    result.map(|result| (result, stats))
}

#[cfg(test)]
mod stream_tail_guard_tests {
    use super::*;
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::provider::{ReadOutputResult, SessionProbe};
    use std::io::Write;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    #[cfg(unix)]
    #[test]
    fn larger_path_rotation_returns_recoverable_failure_without_foreign_terminal() {
        for alive in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let output_path = dir.path().join("stream.jsonl");
            let complete = concat!(
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"original"}]}}"#,
                "\n",
            );
            std::fs::write(&output_path, format!("{complete}{{\"type\":")).unwrap();
            let cancel = Arc::new(crate::services::provider::CancelToken::new());
            let reader_cancel = cancel.clone();
            let (sender, receiver) = mpsc::channel();
            let (finished_sender, finished) = mpsc::channel();
            let reader_path = output_path.to_string_lossy().into_owned();
            let reader = thread::spawn(move || {
                let result = read_output_file_until_result_tracked(
                    &reader_path,
                    0,
                    sender,
                    Some(reader_cancel),
                    SessionProbe::new(move || alive, || true),
                );
                finished_sender.send(result).unwrap();
            });
            // An emitted offset proves the actual reader has opened and read the old FD.
            let first = receiver.recv_timeout(Duration::from_secs(3));
            if first.is_ok() {
                std::fs::rename(&output_path, output_path.with_extension("captured")).unwrap();
                std::fs::write(
                    &output_path,
                    format!(
                        "{}\n{}\n{}",
                        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"foreign"}]}}"#,
                        r#"{"type":"result","subtype":"success","result":"foreign terminal"}"#,
                        " ".repeat(1024),
                    ),
                )
                .unwrap();
            }
            let result = finished.recv_timeout(Duration::from_secs(3));
            // A regressed reader must fail this test without leaking a polling thread.
            cancel.cancelled.store(true, Ordering::Relaxed);
            reader.join().unwrap();
            assert!(
                matches!(first, Ok(StreamMessage::OutputOffset { offset }) if offset == complete.len() as u64)
            );
            let failure = result
                .expect("rotation must return without cancellation")
                .unwrap_err();
            assert!(failure.error.contains("rotated"), "{failure:?}");
            assert!(failure.source_changed);
            let recreation = failure
                .clone()
                .recover_followup(|_| {
                    panic!("source rotation must bypass the Codex fallback closure")
                })
                .unwrap();
            assert!(matches!(
                recreation,
                crate::services::provider::FollowupResult::RecreateSession { .. }
            ));
            assert_eq!(failure.last_offset, complete.len() as u64);
            let messages: Vec<_> = receiver.try_iter().collect();
            assert!(messages.iter().any(|message| matches!(message, StreamMessage::Text { content } if content == "original")));
            assert!(!messages.iter().any(|message| matches!(
                message,
                StreamMessage::Done { .. } | StreamMessage::Error { .. }
            )));
            assert!(!messages.iter().any(|message| matches!(message, StreamMessage::Text { content } if content.contains("foreign"))));
        }
    }

    #[test]
    fn ordinary_read_failure_preserves_followup_watcher_fallback() {
        use crate::services::provider::{FollowupResult, tmux_followup_fallback_after_read_error};
        for (file_len, ready, expected_done) in
            [(64, true, true), (128, true, false), (64, false, false)]
        {
            let failure = ReadOutputFailure::new("Failed to open output file", 64, false);
            let mut fallback_called = false;
            let result = failure
                .recover_followup(|failure| {
                    fallback_called = true;
                    let fallback = tmux_followup_fallback_after_read_error(
                        0,
                        failure.last_offset,
                        Some(file_len),
                        true,
                        ready,
                        true,
                        true,
                    )
                    .expect("ordinary I/O failure retains the live-session fallback");
                    assert_eq!(fallback.last_offset, 64);
                    assert_eq!(fallback.emit_synthetic_done, expected_done);
                    Ok(FollowupResult::Delivered)
                })
                .unwrap();
            assert!(fallback_called);
            assert_eq!(result, FollowupResult::Delivered);
        }
    }

    #[test]
    fn read_output_file_until_result_buffers_split_jsonl_line() {
        let dir = tempfile::tempdir().unwrap();
        let output_path = dir.path().join("stream.jsonl");
        let assistant_line =
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hello world"}]}}"#;
        let split_at = assistant_line.find("lo world").unwrap();
        let first_chunk = &assistant_line[..split_at];
        let second_chunk = format!(
            "{}\n{}\n",
            &assistant_line[split_at..],
            r#"{"type":"result","subtype":"success","result":"done","session_id":"sess-1"}"#
        );
        std::fs::write(&output_path, first_chunk).unwrap();

        let (sender, receiver) = mpsc::channel();
        let reader_path = output_path.to_string_lossy().into_owned();
        let reader = thread::spawn(move || {
            read_output_file_until_result(
                &reader_path,
                0,
                sender,
                None,
                SessionProbe::process(|| true),
            )
        });

        thread::sleep(Duration::from_millis(50));
        assert!(receiver.try_recv().is_err());
        std::fs::OpenOptions::new()
            .append(true)
            .open(&output_path)
            .unwrap()
            .write_all(second_chunk.as_bytes())
            .unwrap();

        let result = reader.join().unwrap().unwrap();
        assert_eq!(
            result,
            ReadOutputResult::Completed {
                offset: (first_chunk.len() + second_chunk.len()) as u64
            }
        );
        let messages = receiver.try_iter().collect::<Vec<_>>();
        assert!(messages.iter().any(
            |message| matches!(message, StreamMessage::Text { content } if content == "hello world")
        ));
        assert!(messages.iter().any(
            |message| matches!(message, StreamMessage::Done { result, .. } if result == "done")
        ));
    }

    /// #3281 forensics pinned as code: the 2026-06-10 incident transcript shape
    /// (user → attachment → assistant thinking → assistant text → attachment
    /// hook record → `system{stop_hook_summary}` → trailing housekeeping). The
    /// producer MUST harvest the assistant text and the `Done` terminator via
    /// the `has_final` fast path — i.e. in the incident scenario the producer
    /// forwarded the response to the bridge; the loss was downstream.
    #[test]
    fn incident_shape_transcript_harvests_text_and_done() {
        let dir = tempfile::tempdir().unwrap();
        let output_path = dir.path().join("incident.jsonl");
        std::fs::write(
            &output_path,
            concat!(
                r#"{"type":"user","timestamp":"2026-06-10T01:34:29.797Z","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#,
                "\n",
                r#"{"type":"attachment","attachment":{"kind":"queued-prompt"}}"#,
                "\n",
                r#"{"type":"assistant","timestamp":"2026-06-10T01:34:35.000Z","message":{"content":[{"type":"thinking","thinking":"considering"}]}}"#,
                "\n",
                r#"{"type":"assistant","timestamp":"2026-06-10T01:34:39.943Z","message":{"model":"claude-x","content":[{"type":"text","text":"Hello! How can I help you today?"}],"usage":{"input_tokens":10,"output_tokens":9}}}"#,
                "\n",
                r#"{"type":"attachment","attachment":{"kind":"hook_success"}}"#,
                "\n",
                r#"{"type":"system","subtype":"stop_hook_summary","timestamp":"2026-06-10T01:34:40.095Z","session_id":"297e6f2f-test"}"#,
                "\n",
                r#"{"type":"system","subtype":"turn_duration","durationMs":10298}"#,
                "\n",
                r#"{"type":"last-prompt","prompt":"hi"}"#,
                "\n",
                r#"{"type":"ai-title","title":"greeting"}"#,
                "\n",
                r#"{"type":"mode","mode":"default"}"#,
                "\n",
                r#"{"type":"permission-mode","mode":"default"}"#,
                "\n",
            ),
        )
        .unwrap();

        let (sender, receiver) = mpsc::channel();
        let (result, stats) = read_output_file_until_result_with_harvest(
            output_path.to_string_lossy().as_ref(),
            0,
            sender,
            None,
            SessionProbe::process(|| true),
        )
        .unwrap();

        assert!(
            matches!(result, ReadOutputResult::Completed { .. }),
            "stop_hook_summary must complete the read via has_final: {result:?}"
        );
        assert!(
            stats.forwarded_messages > 0,
            "incident-shape turn must forward harvested messages: {stats:?}"
        );
        assert!(
            stats.assistant_text_bytes > 0,
            "incident-shape turn must harvest assistant text bytes: {stats:?}"
        );
        let messages: Vec<_> = receiver.try_iter().collect();
        let text_index = messages.iter().position(|message| {
            matches!(message, StreamMessage::Text { content } if content == "Hello! How can I help you today?")
        });
        let done_index = messages
            .iter()
            .position(|message| matches!(message, StreamMessage::Done { .. }));
        let (Some(text_index), Some(done_index)) = (text_index, done_index) else {
            panic!("expected Text then Done, got: {messages:?}");
        };
        assert!(
            text_index < done_index,
            "response text must reach the bridge BEFORE the Done terminator: {messages:?}"
        );
    }

    /// #3281: a tool_use-only turn forwards messages but zero assistant text
    /// bytes — the zero-harvest health gate must therefore key on
    /// `forwarded_messages`, not on `assistant_text_bytes`.
    #[test]
    fn tool_use_only_turn_forwards_messages_without_text_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let output_path = dir.path().join("tool-only.jsonl");
        std::fs::write(
            &output_path,
            concat!(
                r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu-1","name":"Bash","input":{"command":"ls"}}]}}"#,
                "\n",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu-1","content":"ok"}]}}"#,
                "\n",
                r#"{"type":"result","subtype":"success","result":"","session_id":"sess-tool"}"#,
                "\n",
            ),
        )
        .unwrap();

        let (sender, _receiver) = mpsc::channel();
        let (result, stats) = read_output_file_until_result_with_harvest(
            output_path.to_string_lossy().as_ref(),
            0,
            sender,
            None,
            SessionProbe::process(|| true),
        )
        .unwrap();

        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        assert!(
            stats.forwarded_messages > 0,
            "tool_use-only turn still forwards messages: {stats:?}"
        );
        assert_eq!(
            stats.assistant_text_bytes, 0,
            "tool_use-only turn has no assistant text bytes: {stats:?}"
        );
    }

    /// #3292: a window that starts after assistant text and sees only the
    /// `stop_hook_summary` terminator must still forward `Done` to the bridge,
    /// but count as zero-harvest so the observability event can see it.
    #[test]
    fn done_only_window_forwards_done_but_counts_zero_harvest() {
        let dir = tempfile::tempdir().unwrap();
        let output_path = dir.path().join("done-only.jsonl");
        std::fs::write(
            &output_path,
            concat!(
                r#"{"type":"system","subtype":"stop_hook_summary","session_id":"sess-done"}"#,
                "\n",
            ),
        )
        .unwrap();

        let (sender, receiver) = mpsc::channel();
        let (result, stats) = read_output_file_until_result_with_harvest(
            output_path.to_string_lossy().as_ref(),
            0,
            sender,
            None,
            SessionProbe::process(|| true),
        )
        .unwrap();

        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        assert_eq!(stats.forwarded_messages, 0);
        assert_eq!(stats.assistant_text_bytes, 0);
        let messages: Vec<_> = receiver.try_iter().collect();
        assert!(
            messages.iter().any(
                |message| matches!(message, StreamMessage::Done { session_id, .. } if session_id.as_deref() == Some("sess-done"))
            ),
            "Done still reaches the bridge: {messages:?}"
        );
    }
}
