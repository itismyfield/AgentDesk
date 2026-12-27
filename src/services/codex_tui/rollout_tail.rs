mod confirmed_dead_pane;
mod discovery;
use confirmed_dead_pane::ConfirmedDeadPane;
pub use discovery::find_rollout_by_session_id_under;
pub use discovery::{default_codex_home, default_codex_sessions_dir, find_rollout_by_session_id};

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

use crate::services::agent_protocol::StreamMessage;
use crate::services::provider::{CancelToken, ReadOutputResult, cancel_requested};
use crate::services::session_host::HostLiveness;
pub use parser::RolloutRecordDecoder;
use parser::{
    RolloutParseState, process_rollout_line_bytes, task_complete_fallback_supersedes_final_text,
};

mod parser;

pub type UserMessageSink = Box<dyn FnMut(&str) + Send>;

#[cfg(any(test, feature = "test-support"))]
pub fn replay_rollout_file(
    rollout_path: &Path,
    start_offset: u64,
    sender: &Sender<StreamMessage>,
) -> Result<(), String> {
    let mut file = std::fs::File::open(rollout_path).map_err(|error| error.to_string())?;
    let start = super::session::checkpoint::boundary(&mut file, start_offset)
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(start))
        .and_then(|_| file.read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    let mut decoder = RolloutRecordDecoder::default();
    for line in bytes
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| line.ends_with(b"\n"))
    {
        let Ok(record) = serde_json::from_slice(line) else {
            continue;
        };
        for message in decoder.decode(&record).unwrap_or_default() {
            let _ = sender.send(message);
        }
    }
    Ok(())
}

pub fn tail_rollout_file_from_offset<L: Into<HostLiveness>>(
    rollout_path: &Path,
    start_offset: u64,
    session_id: Option<&str>,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    on_user_message: Option<UserMessageSink>,
) -> Result<ReadOutputResult, String> {
    following_source::tail_with_clock(
        (rollout_path, start_offset, session_id.map(str::to_owned)),
        &sender,
        cancel_token,
        is_alive,
        on_user_message,
        std::thread::sleep,
    )
}

mod following_source;

struct RelaySuppressionSender<'a> {
    inner: &'a Sender<StreamMessage>,
    token: &'a Arc<CancelToken>,
}

impl RelaySuppressionSender<'_> {
    fn cancel_observed(&self) -> bool {
        cancel_requested(Some(self.token))
    }

    fn send(&self, message: StreamMessage) {
        if self.cancel_observed() {
            return;
        }
        let _ = self.inner.send(message);
    }
}

fn promote_task_complete_fallback_text(state: &mut RolloutParseState) {
    let Some(text) = state.task_complete_fallback_text.take() else {
        return;
    };
    let had_streamed_text = state.saw_assistant_text;

    let superseded_from = [0, state.last_message_start].into_iter().find(|&start| {
        state
            .final_text
            .get(start..)
            .is_some_and(|streamed| task_complete_fallback_supersedes_final_text(streamed, &text))
    });
    if state.final_text.is_empty() {
        state.push_message_text(&text);
    } else if let Some(start) = superseded_from {
        if had_streamed_text {
            tracing::info!(
                target: "agentdesk::codex_rollout_handoff",
                previous_final_text_len = state.final_text.len(),
                task_complete_fallback_len = text.len(),
                "codex rollout promoted task_complete last_agent_message over streamed text"
            );
        }
        state.replace_message_text_from(start, &text);
    } else if !task_complete_fallback_already_mirrored(&state.final_text, &text) {
        if had_streamed_text {
            tracing::warn!(
                target: "agentdesk::codex_rollout_handoff",
                streamed_len = state.final_text.len(),
                task_complete_fallback_len = text.len(),
                "codex rollout task_complete last_agent_message diverges from streamed text; appending it"
            );
        }
        state.push_message_text(&text);
    }
    state.saw_assistant_text = true;
}

fn task_complete_fallback_already_mirrored(final_text: &str, fallback_text: &str) -> bool {
    let streamed = final_text.trim();
    let fallback = fallback_text.trim();
    if fallback.is_empty() {
        return true;
    }
    let Some(prefix) = streamed.strip_suffix(fallback) else {
        return false;
    };
    let boundary = prefix.trim_end_matches(|c: char| c != '\n' && c.is_whitespace());
    boundary.is_empty() || boundary.ends_with('\n')
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::parser::hosted_terminal_tests::{
        append, event, hosted_token, read_rollout, record, reply, terminal_frames,
    };
    use super::*;
    use std::sync::mpsc;

    #[cfg(unix)]
    #[test]
    fn codex_liveness_growth_during_final_probe_is_read_before_death() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (tx, rx) = mpsc::channel();
        let token = hosted_token(false);
        let turn = event("task_started", Some("t1"))
            + &reply("late answer")
            + &event("task_complete", Some("t1"));
        let mut calls = 0;
        let dead = || {
            calls += 1;
            if calls == 3 {
                std::fs::write(file.path(), &turn).unwrap();
            }
            HostLiveness::DeadOrAbsent
        };
        let result =
            tail_rollout_file_from_offset(file.path(), 0, None, tx, Some(token), dead, None)
                .unwrap();
        assert!(
            matches!(result, ReadOutputResult::Completed { .. }),
            "growth during the death probe was lost: {result:?}"
        );
        let frames: Vec<_> = rx.try_iter().collect();
        assert_eq!(terminal_frames(&frames), ["native:Completed:late answer"]);
    }

    fn collect_rollout(lines: &str, start_offset: u64) -> Vec<StreamMessage> {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), lines).unwrap();
        let (tx, rx) = mpsc::channel();

        replay_rollout_file(file.path(), start_offset, &tx).unwrap();
        drop(tx);
        rx.iter().collect()
    }

    #[cfg(unix)]
    #[test]
    fn codex_tui_final_offset_stops_at_the_last_complete_record_5264() {
        fn tail(body: &str, start_offset: u64) -> u64 {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), body).unwrap();
            let (tx, _rx) = mpsc::channel();
            let token = Some(hosted_token(false));
            let result = tail_rollout_file_from_offset(
                file.path(),
                start_offset,
                None,
                tx,
                token,
                || false,
                None,
            )
            .unwrap();
            let ReadOutputResult::SessionDied { offset } = result else {
                panic!("a dead provider without a terminal ends the read: {result:?}");
            };
            offset
        }

        let meta = record(serde_json::json!({
            "type": "session_meta", "payload": {"id": "final-offset-5264", "cwd": "/tmp/repo"}
        }));
        let first_two = meta.clone() + &reply("first answer");
        let second = reply("second answer");
        let sealed = first_two.clone() + &second;
        let torn = first_two.clone() + &second[..40];
        assert!(
            serde_json::from_str::<serde_json::Value>(&second[..40]).is_err(),
            "the trailing fragment must be unparseable, or it is not a torn record"
        );
        assert_eq!(
            (
                tail(&sealed, 0),
                tail(&torn, 0),
                tail(&torn, meta.len() as u64)
            ),
            (
                sealed.len() as u64,
                first_two.len() as u64,
                first_two.len() as u64
            ),
            "the next read starts here, so a torn record must stay ahead of it"
        );
    }

    #[cfg(unix)]
    fn write_rollout(
        root: &Path,
        relative: &str,
        id: &str,
        cwd: &Path,
        body: &str,
    ) -> std::path::PathBuf {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n{body}",
                serde_json::json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}})
            ),
        )
        .unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn resumed_tail_reads_prior_rollout_append_from_known_offset() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let prior = write_rollout(
            dir.path(),
            "rollout-old.jsonl",
            "session-1",
            cwd.path(),
            &reply("stale"),
        );
        let offset = std::fs::metadata(&prior).unwrap().len();
        let turn = event("task_started", Some("t1"))
            + &reply("fresh append")
            + &event("task_complete", Some("t1"));
        append(&prior, &turn);
        let (tx, rx) = mpsc::channel();

        tail_rollout_file_from_offset(
            &prior,
            offset,
            Some("session-1"),
            tx,
            Some(hosted_token(false)),
            || true,
            None,
        )
        .unwrap();

        let messages = rx.iter().collect::<Vec<_>>();
        assert!(messages.iter().all(
            |message| !matches!(message, StreamMessage::Text { content } if content == "stale")
        ));
        assert!(matches!(
            messages.last(),
            Some(StreamMessage::CodexTuiTerminalDone { result, session_id, .. })
                if result == "fresh append" && session_id.as_deref() == Some("session-1")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn terminal_drain_holds_final_line_without_newline() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let rollout = event("task_started", Some("t1")) + reply("final no newline").trim_end();
        std::fs::write(file.path(), &rollout).unwrap();
        let held = |message: &StreamMessage| matches!(message, StreamMessage::Text { content } if content == "final no newline");
        let mut probes = 0;
        let (result, frames) = read_rollout(file.path(), &hosted_token(false), |_, frames| {
            probes += 1;
            let writing = probes <= 4;
            assert!(!writing || !frames.try_iter().any(|message| held(&message)));
            writing
        });
        let offset = rollout.len() as u64;
        assert_eq!(result, ReadOutputResult::SessionDied { offset });
        assert_eq!(
            frames.iter().filter(|message| held(message)).count(),
            1,
            "{frames:?}"
        );
        assert!(terminal_frames(&frames).is_empty(), "{frames:?}");
    }

    #[cfg(unix)]
    #[test]
    fn relay_suppression_drops_post_cancel_output() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let prefix = serde_json::json!({"type": "session_meta", "payload": {"id": "cancel-suppress", "cwd": cwd.path()}}).to_string() + "\n";
        let rollout = dir.path().join("rollout-cancel.jsonl");
        std::fs::write(&rollout, &prefix).unwrap();

        let token = hosted_token(false);
        let (tx, rx) = mpsc::channel();

        let tail_token = token.clone();
        let tail_path = rollout.clone();
        let (eof, ready) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            tail_rollout_file_from_offset(
                &tail_path,
                0,
                None,
                tx,
                Some(tail_token),
                || {
                    let _ = eof.send(());
                    true
                },
                None,
            )
        });

        ready
            .recv_timeout(Duration::from_millis(50))
            .expect("initial rollout consumed");

        token
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        file.write_all(
            br#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"post_cancel"}]}}
"#,
        )
        .unwrap();
        drop(file);

        let result = handle.join().unwrap().unwrap();
        assert!(
            matches!(result, ReadOutputResult::Cancelled { .. }),
            "tail must surface Cancelled after the token flips, got {:?}",
            result
        );

        let messages: Vec<_> = rx.try_iter().collect();
        assert!(
            messages.iter().all(|m| !matches!(
                m,
                StreamMessage::Text { content } if content.contains("post_cancel")
            )),
            "post-cancel rollout content must NOT be relayed; got messages={:?}",
            messages
        );
        assert!(
            messages.iter().all(|m| !matches!(
                m,
                StreamMessage::Done { .. } | StreamMessage::CodexTuiTerminalDone { .. }
            )),
            "post-cancel Done must NOT be relayed; got messages={:?}",
            messages
        );
    }

    #[cfg(unix)]
    #[test]
    fn commentary_phase_does_not_finalize_before_final_answer() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let message = |phase: &str, text: &str| {
            record(serde_json::json!({"type": "response_item", "payload": {
                "type": "message", "role": "assistant", "phase": phase,
                "content": [{"type": "output_text", "text": text}]
            }}))
        };
        let commentary =
            event("task_started", Some("t1")) + &message("commentary", "working first");
        std::fs::write(file.path(), commentary).unwrap();
        let complete = record(serde_json::json!({"type": "event_msg", "payload": {
            "type": "task_complete", "turn_id": "t1", "last_agent_message": "final answer"
        }}));
        let mut ending = Some(message("final_answer", "final answer") + &complete);
        let (result, remaining) = read_rollout(file.path(), &hosted_token(false), |elapsed, rx| {
            if elapsed >= Duration::from_secs(20)
                && let Some(ending) = ending.take()
            {
                let early: Vec<_> = rx.try_iter().collect();
                assert_eq!(streamed_text_chunks(&early), ["working first"]);
                assert!(terminal_frames(&early).is_empty(), "{early:?}");
                append(file.path(), &ending);
            }
            true
        });
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        assert_eq!(
            terminal_frames(&remaining),
            ["native:Completed:working first\n\nfinal answer"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn task_complete_waits_for_pending_tool_call_output() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let body = concat!(
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"date\"}","call_id":"call-1"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"after tool"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call-1","output":"final tool output"}}"#,
            "\n",
        );
        std::fs::write(file.path(), body).unwrap();
        let (result, messages) = read_rollout(file.path(), &hosted_token(false), |_, _| true);
        let offset = body.len() as u64;
        assert_eq!(result, ReadOutputResult::Completed { offset });
        let tool_result = messages.iter().position(|m| {
            matches!(m, StreamMessage::ToolResult { content, .. } if content.contains("final tool output"))
        });
        assert_eq!(terminal_frames(&messages), ["native:Completed:after tool"]);
        assert!(
            tool_result.is_some_and(|at| at + 1 < messages.len()),
            "ToolResult MUST precede the terminal: {messages:?}"
        );
    }

    fn streamed_text_chunks(messages: &[StreamMessage]) -> Vec<String> {
        messages
            .iter()
            .filter_map(|m| match m {
                StreamMessage::Text { content } => Some(content.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn task_complete_substring_of_commentary_still_lands() {
        let body = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"검증이 끝나면 VERDICT: CLEAN 으로 보고하겠습니다."}]}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"VERDICT: CLEAN"}}"#,
            "\n",
        );
        let messages = collect_rollout(body, 0);
        let Some(StreamMessage::Done { result, .. }) = messages.last() else {
            panic!("turn must finalize with Done, got {messages:?}");
        };
        assert!(
            result.trim_end().ends_with("VERDICT: CLEAN"),
            "terminal body embedded in commentary must still append: {result:?}"
        );
        assert_eq!(result.matches("검증이 끝나면").count(), 1, "{result:?}");

        let body = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"상태 보고.\n\n  VERDICT: CLEAN"}]}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"VERDICT: CLEAN"}}"#,
            "\n",
        );
        let messages = collect_rollout(body, 0);
        let Some(StreamMessage::Done { result, .. }) = messages.last() else {
            panic!("turn must finalize with Done, got {messages:?}");
        };
        assert_eq!(
            result.matches("VERDICT: CLEAN").count(),
            1,
            "indented mirrored suffix must drop, not double: {result:?}"
        );
    }

    fn promote(messages: &[&str], fallback: &str) -> String {
        let mut state = RolloutParseState {
            saw_assistant_text: true,
            task_complete_fallback_text: Some(fallback.to_string()),
            ..Default::default()
        };
        for message in messages {
            state.push_message_text(message);
        }
        promote_task_complete_fallback_text(&mut state);
        state.final_text
    }
}
