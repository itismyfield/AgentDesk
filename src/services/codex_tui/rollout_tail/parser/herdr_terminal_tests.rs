use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
use crate::services::agent_protocol::{CodexTurnError, NativeTerminalKind, StreamMessage};
use crate::services::codex_tui::rollout_tail::following_source::{TailClock, tail_with_clock};
use crate::services::provider::{CancelToken, ProviderKind, ReadOutputResult};
use serde_json::json;
use std::cell::Cell;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, mpsc};
use std::time::Duration;

const LOGICAL: &str = "AgentDesk-codex-hosted-terminal";

pub(in crate::services::codex_tui::rollout_tail) fn record(value: serde_json::Value) -> String {
    format!("{value}\n")
}

pub(in crate::services::codex_tui::rollout_tail) fn event(
    kind: &str,
    turn_id: Option<&str>,
) -> String {
    record(json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn_id}}))
}

pub(in crate::services::codex_tui::rollout_tail) fn reply(text: &str) -> String {
    record(json!({
        "type": "response_item",
        "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]},
    }))
}

pub(in crate::services::codex_tui::rollout_tail) fn running_turn() -> String {
    let meta = record(json!({"type": "session_meta", "payload": {"id": "hosted-session"}}));
    meta + &event("task_started", Some("t1")) + &reply("partial")
}

pub(in crate::services::codex_tui::rollout_tail) fn hosted_token(
    user_stop: bool,
) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    let owner = HostedOwner {
        provider: "codex".into(),
        discord_token_hash: "hash".into(),
        channel_id: "1".into(),
        logical_key: LOGICAL.into(),
        owner_node: "node".into(),
        runtime_root: "/tmp".into(),
    };
    let state = token.prepare_hosted_interrupt(ProviderKind::Codex, &owner);
    state.user_stop.store(user_stop, Ordering::SeqCst);
    token
}

pub(in crate::services::codex_tui::rollout_tail) fn append(path: &Path, bytes: &str) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(bytes.as_bytes()).unwrap();
}

struct RolloutClock {
    elapsed: Cell<Duration>,
}

impl TailClock for RolloutClock {
    fn sleep(&self, duration: Duration) {
        let elapsed = self.elapsed.get() + duration;
        assert!(
            elapsed <= crate::test_support::wait::WAIT_CAP,
            "tail did not finish"
        );
        self.elapsed.set(elapsed);
    }
}

pub(in crate::services::codex_tui::rollout_tail) fn read_rollout(
    path: &Path,
    token: &Arc<CancelToken>,
    pane_alive: impl FnMut(Duration, &Receiver<StreamMessage>) -> bool,
) -> (ReadOutputResult, Vec<StreamMessage>) {
    read_rollout_from(path, 0, token, pane_alive)
}

fn read_rollout_from(
    path: &Path,
    offset: u64,
    token: &Arc<CancelToken>,
    mut pane_alive: impl FnMut(Duration, &Receiver<StreamMessage>) -> bool,
) -> (ReadOutputResult, Vec<StreamMessage>) {
    let clock = RolloutClock {
        elapsed: Cell::new(Duration::ZERO),
    };
    let (tx, frames) = mpsc::channel();
    let result = tail_with_clock(
        (path, offset, Some("hosted-session".into())),
        &tx,
        Some(token.clone()),
        || pane_alive(clock.elapsed.get(), &frames),
        None,
        &clock,
    )
    .unwrap();
    (result, frames.try_iter().collect())
}

pub(in crate::services::codex_tui::rollout_tail) fn terminal_frames(
    frames: &[StreamMessage],
) -> Vec<String> {
    frames
        .iter()
        .filter_map(|frame| match frame {
            StreamMessage::Done { result, .. } => Some(format!("done:{result}")),
            StreamMessage::CodexTuiTerminalDone { kind, result, .. } => {
                Some(format!("native:{kind:?}:{result}"))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_hosted_codex_turn_ends_only_on_its_own_rollout_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let token = hosted_token(false);

    let aborted = dir.path().join("aborted.jsonl");
    let running = running_turn();
    std::fs::write(&aborted, &running).unwrap();
    let abort = event("turn_aborted", Some("t1"));
    let offset = (running.len() + abort.len()) as u64;
    let next_turn = event("task_started", Some("t2")) + &reply("next turn");
    let mut ending = Some(abort + &next_turn);
    let past_drain = Duration::from_millis(1600);
    let (result, frames) = read_rollout(&aborted, &token, |elapsed, frames| {
        if elapsed >= past_drain
            && let Some(ending) = ending.take()
        {
            assert!(
                terminal_frames(&frames.try_iter().collect::<Vec<_>>()).is_empty(),
                "past the drain a Hosted turn without its terminal is not done"
            );
            append(&aborted, &ending);
        }
        true
    });
    assert!(ending.is_none(), "the reader keeps reading past the drain");
    assert_eq!(result, ReadOutputResult::Completed { offset });
    assert_eq!(terminal_frames(&frames), ["native:Aborted:partial"]);
    let Some(StreamMessage::CodexTuiTerminalDone {
        complete_record_end,
        tmux_session_name,
        turn_nonce,
        error,
        ..
    }) = frames.last()
    else {
        panic!("the abort is the last frame: {frames:?}");
    };
    assert_eq!(*complete_record_end, offset);
    assert!(error.is_none());
    assert_eq!(tmux_session_name, LOGICAL);
    assert_eq!(Some(turn_nonce.as_str()), token.turn_nonce());

    let stopped = hosted_token(true);
    let completed = dir.path().join("completed.jsonl");
    std::fs::write(
        &completed,
        running_turn() + &event("task_complete", Some("t1")),
    )
    .unwrap();
    let (result, frames) = read_rollout(&completed, &stopped, |_, _| true);
    assert!(matches!(result, ReadOutputResult::Completed { .. }));
    assert_eq!(terminal_frames(&frames), ["native:Completed:partial"]);

    let unnamed = dir.path().join("unnamed.jsonl");
    std::fs::write(&unnamed, running_turn() + &event("turn_aborted", None)).unwrap();
    let mut checked_unnamed = false;
    let (result, frames) = read_rollout(&unnamed, &token, |elapsed, _| {
        checked_unnamed = elapsed >= Duration::from_millis(500);
        !checked_unnamed
    });
    assert!(checked_unnamed, "an unnamed abort ends nothing");
    assert!(matches!(result, ReadOutputResult::SessionDied { .. }));
    assert!(
        terminal_frames(&frames).is_empty(),
        "a dead pane is no terminal: {frames:?}"
    );
}

#[test]
fn a_saved_compact_boundary_accepts_only_its_preceding_end_in_live_tail_and_replay() {
    use crate::services::codex::hosted_turn::capture_codex_start;
    use crate::services::provider::cancel_token_claude_interrupt::OwnTurnRead;

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("compact.jsonl");
    let complete = |ended: &str| {
        record(
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":ended,"last_agent_message":"old compact body"}}),
        )
    };
    let compact = Some("compact");
    for (prior, old, accepted) in [
        (compact, complete("compact"), true),
        (compact, complete("foreign"), false),
        (compact, complete("compact").repeat(2), false),
        (compact, quota(compact, "old error"), true),
        (compact, quota(Some("foreign"), "foreign"), false),
        (compact, quota(compact, "old error").repeat(2), false),
        (None, quota(Some("t0"), "foreign"), false),
    ] {
        let mut prefix = record(json!({"type":"session_meta","payload":{"id":"hosted-session"}}));
        if let Some(turn) = prior {
            prefix += &record(
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn,"root_turn_id":turn}}),
            );
            prefix += &record(json!({"type":"compacted","payload":{"turn_id":turn}}));
        }
        std::fs::write(&path, &prefix).unwrap();
        let start = capture_codex_start("nonce", &path).unwrap();
        assert_eq!(start.offset, prefix.len() as u64);
        assert_eq!(start.prior_turn.as_deref(), prior);
        let token = hosted_token(false);
        let interrupt = token.hosted_interrupt_state().unwrap();
        assert!(interrupt.record_turn_start(start.clone()));
        append(&path, &old);
        let before = std::fs::metadata(&path).unwrap().len();
        append(&path, &event("task_started", Some("new")));
        if accepted {
            let own = start.codex_own_turn().unwrap();
            assert_eq!(own.started_at, before);
            assert_eq!(own.turn_id, "new");
        } else {
            assert_eq!(start.codex_own_turn(), Err(OwnTurnRead::Foreign));
        }
        append(
            &path,
            &(reply("new reply") + &event("task_complete", Some("new"))),
        );
        let end = std::fs::metadata(&path).unwrap().len();
        let (result, frames) = read_rollout_from(&path, start.offset, &token, |_, _| accepted);
        let replay = super::RolloutRecordDecoder::replay_hosted_turn(
            &mut std::fs::File::open(&path).unwrap(),
            start.offset,
            end,
            &token,
        );
        if accepted {
            assert_eq!(result, ReadOutputResult::Completed { offset: end });
            assert_eq!(
                terminal_proof(&frames),
                (NativeTerminalKind::Completed, end, "new reply", None)
            );
            let replay = replay.unwrap();
            assert_eq!(replay.kind, NativeTerminalKind::Completed);
            assert_eq!(replay.end, end);
            assert_eq!(replay.result, "new reply");
            assert!(replay.error.is_none());
        } else {
            assert!(
                matches!(result, ReadOutputResult::SessionDied { .. }),
                "prior={prior:?} old={old} result={result:?} replay={replay:?}"
            );
            assert!(terminal_frames(&frames).is_empty());
            assert!(replay.is_none());
        }
    }
}

#[test]
fn a_tail_without_its_stop_state_is_refused_before_reading() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), running_turn()).unwrap();
    for token in [None, Some(Arc::new(CancelToken::new()))] {
        let (tx, frames) = mpsc::channel();
        let read = crate::services::codex_tui::rollout_tail::tail_rollout_file_from_offset(
            file.path(),
            0,
            None,
            tx,
            token,
            || true,
            None,
        );
        assert!(read.is_err(), "{read:?}");
        assert_eq!(frames.try_iter().count(), 0);
    }
}

#[test]
fn a_hosted_reply_never_takes_another_turns_fallback_body() {
    let dir = tempfile::tempdir().unwrap();
    let token = hosted_token(false);
    let complete = |turn: &str, text: &str| {
        record(
            json!({"type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn,
            "last_agent_message": text}}),
        )
    };
    let body = running_turn() + &complete("t0", "foreign answer") + &complete("t1", "own partial");
    let fallback = dir.path().join("fallback.jsonl");
    std::fs::write(&fallback, body).unwrap();
    let (result, frames) = read_rollout(&fallback, &token, |_, _| true);
    assert!(matches!(result, ReadOutputResult::Completed { .. }));
    assert_eq!(terminal_frames(&frames), ["native:Completed:own partial"]);
}

#[test]
fn hosted_terminal_body_applies_mirror_superset_and_append_once() {
    let root = tempfile::tempdir().unwrap();
    for (case, fallback, expected) in [
        ("mirror", "partial", "partial"),
        ("superset", "complete partial", "complete partial"),
        ("divergent", "final answer", "partial\n\nfinal answer"),
    ] {
        let terminal = record(json!({"type": "event_msg", "payload": {
            "type": "task_complete", "turn_id": "t1", "last_agent_message": fallback
        }}));
        let path = root.path().join(format!("{case}.jsonl"));
        let rollout = running_turn() + &terminal + &terminal;
        std::fs::write(&path, &rollout).unwrap();
        let token = hosted_token(false);
        let (result, frames) = read_rollout(&path, &token, |_, _| true);
        assert!(
            matches!(result, ReadOutputResult::Completed { .. }),
            "{case}"
        );
        let (kind, offset, body, _) = terminal_proof(&frames);
        assert_eq!(kind, NativeTerminalKind::Completed, "{case}");
        assert_eq!(offset as usize, rollout.len() - terminal.len(), "{case}");
        assert_eq!(body, expected, "{case}");
    }
}

fn quota(turn: Option<&str>, message: &str) -> String {
    record(json!({
        "type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn,
        "error": {"message": message, "codex_error_info": "usage_limit_exceeded"}}
    }))
}

fn terminal_proof(
    frames: &[StreamMessage],
) -> (NativeTerminalKind, u64, &str, Option<&CodexTurnError>) {
    let mut terminals = frames.iter().filter(|frame| {
        matches!(
            frame,
            StreamMessage::CodexTuiTerminalDone { .. }
                | StreamMessage::Done { .. }
                | StreamMessage::Error { .. }
        )
    });
    let Some(StreamMessage::CodexTuiTerminalDone {
        kind,
        complete_record_end,
        result,
        error,
        ..
    }) = terminals.next()
    else {
        panic!("expected one typed terminal: {frames:?}");
    };
    assert!(terminals.next().is_none(), "{frames:?}");
    (*kind, *complete_record_end, result, error.as_ref())
}

#[test]
fn codex_task_complete_error_has_one_own_live_and_replayed_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("error.jsonl");
    let token = hosted_token(false);
    let completed = NativeTerminalKind::Completed;
    let expected = CodexTurnError {
        message: "Usage limit reached.".into(),
        code: "usage_limit_exceeded".into(),
    };
    let pending = record(json!({"type": "response_item", "payload": {
        "type": "function_call", "call_id": "tool", "name": "test"
    }}));
    let distractors = quota(Some("t0"), "foreign") + &quota(None, "anonymous");
    let ending = quota(Some("t1"), &expected.message);
    let no_body = event("task_started", Some("t1"));
    let ordinary = event("task_complete", Some("t1"));
    for (start, terminal, body, error) in [
        (running_turn(), ending.as_str(), "partial", Some(&expected)),
        (
            running_turn() + &pending,
            ending.as_str(),
            "partial",
            Some(&expected),
        ),
        (running_turn(), ordinary.as_str(), "partial", None),
        (no_body, ending.as_str(), "", Some(&expected)),
    ] {
        let accepted = start + &distractors + terminal;
        let end = accepted.len() as u64;
        let all = accepted + &event("task_started", Some("t2")) + &reply("next turn");
        std::fs::write(&path, &all).unwrap();
        let (read, frames) = read_rollout(&path, &token, |_, _| true);
        assert_eq!(read, ReadOutputResult::Completed { offset: end });
        assert_eq!(terminal_proof(&frames), (completed, end, body, error));
        let span = super::RolloutRecordDecoder::replay_hosted_turn(
            &mut std::fs::File::open(&path).unwrap(),
            0,
            all.len() as u64,
            &token,
        )
        .unwrap();
        assert_eq!(span.kind, completed);
        assert_eq!(span.end, end);
        assert_eq!(span.result, body);
        assert_eq!(span.error.as_ref(), error);
    }

    std::fs::write(&path, running_turn() + &ending).unwrap();
    token.cancelled.store(true, Ordering::SeqCst);
    let (read, frames) = read_rollout(&path, &token, |_, _| true);
    assert_eq!(read, ReadOutputResult::Cancelled { offset: 0 });
    assert!(frames.is_empty());
}

#[test]
fn task_complete_error_stops_at_its_own_record_in_live_tail_and_hosted_replay() {
    use super::RolloutRecordDecoder;

    let fixture =
        include_str!("../../../../../tests/fixtures/tui_input/codex-task-complete-error.jsonl");
    let end = fixture
        .split_inclusive('\n')
        .take(3)
        .map(str::len)
        .sum::<usize>() as u64;
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), fixture).unwrap();
    let token = hosted_token(false);
    let (hosted, frames) = read_rollout(file.path(), &token, |_, _| true);
    assert!(matches!(hosted, ReadOutputResult::Completed { offset } if offset == end));
    assert!(matches!(
        frames.as_slice(),
        [StreamMessage::CodexTuiTerminalDone { complete_record_end, result, .. }]
            if *complete_record_end == end && result.is_empty()
    ));
    let replay = RolloutRecordDecoder::replay_hosted_turn(
        &mut file.reopen().unwrap(),
        0,
        fixture.len() as u64,
        &token,
    )
    .unwrap();
    assert_eq!(replay.end, end);
    assert_eq!(replay.error.unwrap().code, "usage_limit_exceeded");
}

#[test]
fn streaming_decoder_emits_error_not_same_record_done_and_accepts_a_successor() {
    let fixture =
        include_str!("../../../../../tests/fixtures/tui_input/codex-task-complete-error.jsonl");
    let mut lines = fixture
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap());
    let mut decoder = super::RolloutRecordDecoder::default();
    let start = lines.next().unwrap();
    let foreign = lines.next().unwrap();
    let own = lines.next().unwrap();
    assert!(decoder.decode(&start).unwrap().is_empty());
    assert!(decoder.decode(&foreign).unwrap().is_empty());
    assert!(matches!(
        decoder.decode(&own).unwrap().as_slice(),
        [StreamMessage::Error { stderr, .. }] if stderr == "usage_limit_exceeded"
    ));
    assert!(decoder.decode(&own).unwrap().is_empty());
    assert!(decoder.decode(&lines.next().unwrap()).unwrap().is_empty());
    assert!(
        decoder
            .decode(&lines.next().unwrap())
            .unwrap()
            .iter()
            .all(|msg| !matches!(msg, StreamMessage::Error { .. }))
    );
    assert!(decoder.reading_started_turn());
}
