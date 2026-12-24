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
pub(crate) mod provenance;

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
        &following_source::SystemTailClock,
    )
}

mod following_source;

/// Relay suppression wrapper for `Sender<StreamMessage>` used by the Codex
/// TUI rollout tail.
///
/// Contract (see docs/codex-tui-cancel-boundary.md):
/// - Once the shared `CancelToken` is flipped to cancelled, every subsequent
///   `send` is dropped silently. There is no "drain the in-flight assistant
///   text first" carve-out: a cancel is a hard relay boundary.
/// - This is the single producer-side enforcement point. The bridge / watcher
///   consumers will also drain `rx` after cancel but the canonical guarantee
///   that no post-cancel `StreamMessage` is emitted lives here, in the only
///   thread that owns the rollout file.
/// - `cancel_observed()` is a snapshot of the shared flag and is used by the
///   read loop to decide whether to return `ReadOutputResult::Cancelled` —
///   it MUST remain consistent with the actual `send` suppression so a tail
///   that returned `Cancelled` is guaranteed to have stopped emitting.
struct RelaySuppressionSender<'a> {
    inner: &'a Sender<StreamMessage>,
    cancel_token: Option<&'a CancelToken>,
}

impl<'a> RelaySuppressionSender<'a> {
    fn new(inner: &'a Sender<StreamMessage>, cancel_token: Option<&'a CancelToken>) -> Self {
        Self {
            inner,
            cancel_token,
        }
    }

    fn cancel_observed(&self) -> bool {
        cancel_requested(self.cancel_token)
    }

    fn send(&self, message: StreamMessage) {
        if self.cancel_observed() {
            // Post-cancel relay suppression. Dropping the message here is
            // intentional: the cancelled turn must not emit any further
            // StreamMessage so the bridge does not relay it to Discord or
            // mutate inflight state on its behalf.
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

    // Always consume the authoritative body: replace what it supersedes (whole
    // text or last message), drop a proven mirror, append anything else.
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
        // Real Codex rollouts end the stream with this body; a divergent one is
        // delivered rather than dropped, and surfaced because it is unexpected.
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

// Drop only an exact or message-boundary suffix mirror; a mid-message match appends.
// Non-newline whitespace (indentation, NBSP) after the boundary newline is tolerated.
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
    use super::parser::herdr_terminal_tests::{
        append, event, herdr_token, read_rollout, record, reply, terminal_frames,
    };
    use super::parser::token_count_status;
    use super::*;
    use std::io::Write;
    use std::sync::mpsc;

    #[cfg(unix)]
    #[test]
    fn codex_liveness_confirmed_death_requires_three_probes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (tx, _rx) = mpsc::channel();
        let token = herdr_token(false);
        let mut calls = 0;
        let dead = || {
            calls += 1;
            HostLiveness::DeadOrAbsent
        };
        let result =
            tail_rollout_file_from_offset(file.path(), 0, None, tx, Some(token), dead, None)
                .unwrap();
        assert!(matches!(
            result,
            ReadOutputResult::SessionDied { offset: 0 }
        ));
        assert_eq!(calls, 3, "a single negative must not end the tail");
    }

    #[cfg(unix)]
    #[test]
    fn codex_liveness_growth_during_final_probe_is_read_before_death() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (tx, rx) = mpsc::channel();
        let token = herdr_token(false);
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

    #[cfg(unix)]
    #[test]
    fn codex_temporary_eof_accepts_later_output_once() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let (tx, rx) = mpsc::channel();
        let token = herdr_token(false);
        let turn = event("task_started", Some("t1"))
            + &reply("after EOF")
            + &event("task_complete", Some("t1"));
        let mut probes = 0;
        let seen = || {
            probes += 1;
            match probes {
                1 => HostLiveness::DeadOrAbsent,
                2 => HostLiveness::Live,
                3 => {
                    std::fs::write(file.path(), &turn).unwrap();
                    HostLiveness::Live
                }
                _ => HostLiveness::DeadOrAbsent,
            }
        };
        let result =
            tail_rollout_file_from_offset(file.path(), 0, None, tx, Some(token), seen, None)
                .unwrap();
        assert!(probes >= 3);
        let offset = turn.len() as u64;
        assert_eq!(result, ReadOutputResult::Completed { offset });
        let frames: Vec<_> = rx.try_iter().collect();
        assert_eq!(terminal_frames(&frames), ["native:Completed:after EOF"]);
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
            let token = Some(herdr_token(false));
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

    // #2795 — `find_rollout_by_session_id_under` must match codex rollout
    // filenames by their trailing `-<session_id>.jsonl` suffix so dcserver
    // recovery can re-attach to the live codex pane after a mid-turn restart
    // when the AgentDesk-side relay JSONL is missing.
    #[test]
    fn find_rollout_by_session_id_matches_uuid_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("2026").join("05").join("27");
        std::fs::create_dir_all(&sub).unwrap();
        let target =
            sub.join("rollout-2026-05-27T05-50-07-019e660d-4859-7522-9cee-8ba7c4e7c743.jsonl");
        std::fs::write(&target, "{}\n").unwrap();
        let unrelated =
            sub.join("rollout-2026-05-27T05-50-07-deadbeef-0000-0000-0000-000000000000.jsonl");
        std::fs::write(&unrelated, "{}\n").unwrap();

        let resolved =
            find_rollout_by_session_id_under(dir.path(), "019e660d-4859-7522-9cee-8ba7c4e7c743");
        assert_eq!(resolved.as_deref(), Some(target.as_path()));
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

    #[test]
    fn codex_token_count_context_uses_last_usage_not_total_usage() {
        let payload = serde_json::json!({
            "info": {
                "last_token_usage": {
                    "input_tokens": 117_600_u64,
                    "cached_input_tokens": 100_000_u64,
                    "output_tokens": 50_u64
                },
                "total_token_usage": {
                    "input_tokens": 2_300_000_u64,
                    "cached_input_tokens": 2_200_000_u64,
                    "output_tokens": 41_600_u64
                }
            }
        });

        match token_count_status(&payload).expect("last_token_usage should emit status") {
            StreamMessage::StatusUpdate {
                input_tokens,
                cache_read_tokens,
                output_tokens,
                ..
            } => {
                assert_eq!(input_tokens, Some(17_600));
                assert_eq!(cache_read_tokens, Some(100_000));
                assert_eq!(output_tokens, Some(50));
                let usage = crate::db::turns::TurnTokenUsage {
                    input_tokens: input_tokens.unwrap_or(0),
                    cache_create_tokens: 0,
                    cache_read_tokens: cache_read_tokens.unwrap_or(0),
                    output_tokens: output_tokens.unwrap_or(0),
                };
                assert_eq!(usage.context_occupancy_input_tokens(), 117_600);
            }
            other => panic!("expected StatusUpdate, got {other:?}"),
        }
    }

    #[test]
    fn codex_token_count_total_only_keeps_context_unknown() {
        let payload = serde_json::json!({
            "info": {
                "total_token_usage": {
                    "input_tokens": 2_300_000_u64,
                    "cached_input_tokens": 2_200_000_u64,
                    "output_tokens": 41_600_u64
                }
            }
        });

        match token_count_status(&payload).expect("total output can still emit telemetry") {
            StreamMessage::StatusUpdate {
                input_tokens,
                cache_read_tokens,
                output_tokens,
                ..
            } => {
                assert_eq!(input_tokens, None);
                assert_eq!(cache_read_tokens, None);
                assert_eq!(output_tokens, Some(41_600));
            }
            other => panic!("expected StatusUpdate, got {other:?}"),
        }
    }

    #[test]
    fn starts_at_known_offset_to_avoid_stale_replay() {
        let stale = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"stale"}]}}"#,
            "\n",
        );
        let fresh = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"fresh"}]}}"#,
            "\n",
        );
        let messages = collect_rollout(&format!("{stale}{fresh}"), stale.len() as u64);

        assert!(messages.iter().all(
            |message| !matches!(message, StreamMessage::Text { content } if content == "stale")
        ));
        assert!(messages.iter().any(
            |message| matches!(message, StreamMessage::Text { content } if content == "fresh")
        ));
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
            Some(herdr_token(false)),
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
        let (result, frames) = read_rollout(file.path(), &herdr_token(false), |_, frames| {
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
        // #2172 cancel boundary: once the cancel token flips, the rollout
        // tail MUST stop emitting StreamMessages — even for lines that were
        // already buffered or are written to the rollout AFTER cancel. The
        // bridge / Discord must not see a single post-cancel frame for the
        // cancelled turn.
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let prefix = serde_json::json!({"type": "session_meta", "payload": {"id": "cancel-suppress", "cwd": cwd.path()}}).to_string() + "\n";
        let rollout = dir.path().join("rollout-cancel.jsonl");
        std::fs::write(&rollout, &prefix).unwrap();

        let token = herdr_token(false);
        let (tx, rx) = mpsc::channel();

        // Spawn the tail. We cancel before any assistant text appears, then
        // append a "post_cancel" assistant message and verify it is never
        // delivered.
        let tail_token = token.clone();
        let tail_path = rollout.clone();
        let handle = std::thread::spawn(move || {
            tail_rollout_file_from_offset(&tail_path, 0, None, tx, Some(tail_token), || true, None)
        });

        // Let the tail consume session_meta and reach the EOF wait.
        std::thread::sleep(Duration::from_millis(50));

        // Fire the cancel BEFORE writing more rollout content, so the tail
        // observes cancel in the wait loop AND the relay-suppression
        // sender drops the post-cancel append even if a race lets the read
        // pick it up.
        token
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);

        // Append a post-cancel assistant text that, without suppression,
        // would be relayed to Discord as part of the cancelled turn.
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
    fn two_segments_with_long_pause_emits_full_response() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let first = event("task_started", Some("t1")) + &reply("segment1");
        std::fs::write(file.path(), first).unwrap();
        let mut second = Some(reply("segment2") + &event("task_complete", Some("t1")));
        let (result, messages) = read_rollout(file.path(), &herdr_token(false), |elapsed, _| {
            if elapsed >= Duration::from_secs(20)
                && let Some(second) = second.take()
            {
                append(file.path(), &second);
            }
            true
        });
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        assert_eq!(
            streamed_text_chunks(&messages),
            ["segment1", "\n\nsegment2"]
        );
        assert_eq!(
            terminal_frames(&messages),
            ["native:Completed:segment1\n\nsegment2"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn tool_search_pause_does_not_emit_premature_done() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let search = |kind: &str, status: &str| {
            record(serde_json::json!({"type": "response_item", "payload": {
                "type": kind, "call_id": "search-1", "status": status
            }}))
        };
        let open = event("task_started", Some("t1"))
            + &reply("segment1")
            + &search("tool_search_call", "in_progress");
        std::fs::write(file.path(), open).unwrap();
        let mut rest = Some(
            search("tool_search_output", "completed")
                + &reply("segment2")
                + &event("task_complete", Some("t1")),
        );
        let (result, messages) = read_rollout(file.path(), &herdr_token(false), |elapsed, _| {
            if elapsed >= Duration::from_secs(20)
                && let Some(rest) = rest.take()
            {
                append(file.path(), &rest);
            }
            true
        });
        assert!(matches!(result, ReadOutputResult::Completed { .. }));
        assert_eq!(
            terminal_frames(&messages),
            ["native:Completed:segment1\n\nsegment2"]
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
        let (result, remaining) = read_rollout(file.path(), &herdr_token(false), |elapsed, rx| {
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

    #[test]
    fn task_complete_last_agent_message_promotes_full_body_over_streamed_tail() {
        let mut full_body = String::from("[E2E:E15:BEGIN]\n");
        for line in 1..=160 {
            full_body.push_str(&format!("E15-LINE-{line:03}\n"));
            if line == 80 {
                full_body.push_str("[E2E:E15:MID]\n");
            }
        }
        full_body.push_str("[E2E:E15:END]");
        let mut streamed_tail = String::new();
        for line in 150..=160 {
            streamed_tail.push_str(&format!("E15-LINE-{line:03}\n"));
        }
        streamed_tail.push_str("[E2E:E15:END]");
        let body = [
            serde_json::json!({
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "phase": "final_answer",
                    "content": [{"type": "output_text", "text": streamed_tail.clone()}]
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "event_msg",
                "payload": {
                    "type": "task_complete",
                    "turn_id": "t1",
                    "last_agent_message": full_body.clone()
                }
            })
            .to_string(),
        ]
        .join("\n")
            + "\n";

        let messages = collect_rollout(&body, 0);

        assert!(
            messages
                .iter()
                .any(|message| matches!(message, StreamMessage::Text { content } if content == &streamed_tail)),
            "streamed handoff should still expose the raw tail text event: {messages:?}"
        );
        assert!(matches!(
            messages.last(),
            Some(StreamMessage::Done { result, .. }) if result == &full_body
        ));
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
        let (result, messages) = read_rollout(file.path(), &herdr_token(false), |_, _| true);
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

    // #3343: collect the streamed text chunks in emission order so the
    // boundary-separator assertions read the surface a frozen
    // watcher/bridge `push_str(&content)` consumer would concatenate.
    fn streamed_text_chunks(messages: &[StreamMessage]) -> Vec<String> {
        messages
            .iter()
            .filter_map(|m| match m {
                StreamMessage::Text { content } => Some(content.clone()),
                _ => None,
            })
            .collect()
    }

    // #3343 (1) — pins the bug. Two DISTINCT assistant `response_item/message`
    // records (the real Codex rollout shape) must NOT collapse into a
    // `보겠습니다.로그` wall when their `StreamMessage::Text` content is appended
    // with a raw `push_str`. The second chunk must carry a `\n\n` boundary so
    // the joined surface separates the two messages. FAILS on base, where the
    // emitted Text is the raw `text` with no separator.
    #[test]
    fn distinct_codex_messages_join_with_paragraph_boundary() {
        let messages = collect_rollout(
            concat!(
                r#"{"type":"session_meta","payload":{"id":"sep-1","cwd":"/tmp/repo"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"로그 꼬리를 확인해 보겠습니다."}]}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"release workspace 정리를 진행합니다."}]}}"#,
                "\n",
            ),
            0,
        );
        let chunks = streamed_text_chunks(&messages);
        assert_eq!(chunks.len(), 2, "two distinct messages -> two chunks");
        assert_eq!(chunks[0], "로그 꼬리를 확인해 보겠습니다.");
        // The boundary travels with the second chunk so the frozen consumer's
        // raw push_str renders readable separation.
        assert_eq!(chunks[1], "\n\nrelease workspace 정리를 진행합니다.");

        let joined = chunks.concat();
        assert!(
            joined.contains("보겠습니다.\n\nrelease workspace"),
            "distinct Codex messages must keep a paragraph boundary, not \
             collapse into `보겠습니다.release`; got {joined:?}"
        );
        assert!(
            !joined.contains("보겠습니다.release"),
            "the unseparated `문장.다음문장` wall must not appear; got {joined:?}"
        );
    }

    // #3343 r2 review P2 — commentary-only turn whose `task_complete` carries
    // the SAME body as the mirrored commentary must not duplicate it in
    // `final_text`. FAILS on 26fa75fd4: the `!saw_assistant_text` append path
    // ignored the already-mirrored commentary and appended the fallback again.
    #[test]
    fn commentary_only_task_complete_does_not_duplicate_body() {
        let body = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"중간 점검 코멘트입니다."}]}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"중간 점검 코멘트입니다."}}"#,
            "\n",
        );
        let messages = collect_rollout(body, 0);
        let Some(StreamMessage::Done { result, .. }) = messages.last() else {
            panic!("turn must finalize with Done, got {messages:?}");
        };
        assert_eq!(
            result.matches("중간 점검 코멘트입니다.").count(),
            1,
            "commentary-only task_complete must carry the body exactly once: {result:?}"
        );
        // Superset fallback still supersedes the mirrored commentary (replace,
        // not append): the authoritative terminal body wins without doubling.
        let body = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"코멘트 본문."}]}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"서문.\n\n코멘트 본문."}}"#,
            "\n",
        );
        let messages = collect_rollout(body, 0);
        let Some(StreamMessage::Done { result, .. }) = messages.last() else {
            panic!("turn must finalize with Done, got {messages:?}");
        };
        assert_eq!(
            result.matches("코멘트 본문.").count(),
            1,
            "superseding fallback must replace, never double: {result:?}"
        );
        assert!(result.starts_with("서문."), "{result:?}");
    }

    // #3343 r3 review P2 — a short canonical terminal body that appears only
    // as a mid-sentence SUBSTRING of the mirrored commentary is genuinely new
    // and must append, not drop. FAILS on the r2 fix: arbitrary
    // `contains(text.trim())` treated the embedded quote as already mirrored
    // and finalized on the commentary alone.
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
        // The mirrored-equality drop still holds: a fallback that ends the
        // accumulated text at a message boundary lands exactly once.
        assert_eq!(result.matches("검증이 끝나면").count(), 1, "{result:?}");

        // r4 P3 — an INDENTED mirrored body is still "already mirrored": the
        // boundary check tolerates horizontal whitespace after the newline.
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

    /// Promotes `fallback` over `messages` and returns the final text plus the
    /// handoff log lines it emitted.
    fn promote_with_logs(streamed: bool, messages: &[&str], fallback: &str) -> (String, String) {
        #[derive(Clone, Default)]
        struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Logs {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish();
        let mut state = RolloutParseState {
            saw_assistant_text: streamed,
            task_complete_fallback_text: Some(fallback.to_string()),
            ..Default::default()
        };
        for message in messages {
            state.push_message_text(message);
        }
        crate::logging::test_capture::pin_callsite_interest();
        tracing::subscriber::with_default(subscriber, || {
            promote_task_complete_fallback_text(&mut state)
        });
        let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        (state.final_text, logs)
    }

    #[test]
    fn task_complete_body_matching_only_the_last_message_lands_once() {
        let (text, logs) = promote_with_logs(true, &["[C]", "[T]"], "[H]\n[T]");
        assert_eq!(
            text, "[C]\n\n[H]\n[T]",
            "a body superseding the tail replaces it"
        );
        assert!(!logs.contains("WARN"), "{logs:?}");
        let (text, logs) = promote_with_logs(true, &["[C]", "\u{a0}[T]"], "\u{a0}[T]");
        assert_eq!(
            text, "[C]\n\n\u{a0}[T]",
            "a mirror led by NBSP is still a mirror"
        );
        assert!(logs.is_empty(), "{logs:?}");
    }
}
