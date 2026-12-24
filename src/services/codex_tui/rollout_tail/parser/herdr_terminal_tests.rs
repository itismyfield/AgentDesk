use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
use crate::services::agent_protocol::{CodexTurnError, NativeTerminalKind, StreamMessage};
use crate::services::codex_tui::rollout_tail::{
    RolloutTailOptions,
    following_source::{TailClock, tail_with_clock},
};
use crate::services::provider::{CancelToken, ProviderKind, ReadOutputResult};
use serde_json::json;
use std::cell::Cell;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const LOGICAL: &str = "AgentDesk-codex-herdr-terminal";

fn record(value: serde_json::Value) -> String {
    format!("{value}\n")
}

fn event(kind: &str, turn_id: Option<&str>) -> String {
    record(json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn_id}}))
}

fn reply(text: &str) -> String {
    record(json!({
        "type": "response_item",
        "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]},
    }))
}

/// A rollout whose turn `t1` has streamed text and no terminal record yet.
fn running_turn() -> String {
    let meta = record(json!({"type": "session_meta", "payload": {"id": "herdr-session"}}));
    meta + &event("task_started", Some("t1")) + &reply("partial")
}

fn herdr_token(user_stop: bool) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    let owner = HostedOwner {
        provider: "codex".into(),
        discord_token_hash: "hash".into(),
        channel_id: "1".into(),
        logical_key: LOGICAL.into(),
        owner_node: "node".into(),
        runtime_root: "/tmp".into(),
    };
    let state = token.prepare_herdr_interrupt(ProviderKind::Codex, &owner);
    state.user_stop.store(user_stop, Ordering::SeqCst);
    token
}

fn append(path: &Path, bytes: &str) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(bytes.as_bytes()).unwrap();
}

struct RolloutClock {
    began: Instant,
    elapsed: Cell<Duration>,
}

impl TailClock for RolloutClock {
    fn now(&self) -> Instant {
        self.began + self.elapsed.get()
    }

    fn sleep(&self, duration: Duration) {
        let elapsed = self.elapsed.get() + duration;
        assert!(
            elapsed <= crate::test_support::wait::WAIT_CAP,
            "tail did not finish"
        );
        self.elapsed.set(elapsed);
    }
}

fn read_rollout(
    path: &Path,
    token: &Arc<CancelToken>,
    settlement: bool,
    pane_alive: impl FnMut(Duration, &Receiver<StreamMessage>) -> bool,
) -> (ReadOutputResult, Vec<StreamMessage>) {
    read_rollout_with_options(path, token, settlement, Default::default(), pane_alive)
}

fn read_rollout_with_options(
    path: &Path,
    token: &Arc<CancelToken>,
    settlement: bool,
    options: RolloutTailOptions,
    mut pane_alive: impl FnMut(Duration, &Receiver<StreamMessage>) -> bool,
) -> (ReadOutputResult, Vec<StreamMessage>) {
    use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;

    struct SettlementOverride(bool);
    impl Drop for SettlementOverride {
        fn drop(&mut self) {
            HERDR_SETTLEMENT_OVERRIDE.set(self.0);
        }
    }

    let _settlement = SettlementOverride(HERDR_SETTLEMENT_OVERRIDE.replace(settlement));
    let clock = RolloutClock {
        began: Instant::now(),
        elapsed: Cell::new(Duration::ZERO),
    };
    let (tx, frames) = mpsc::channel();
    let (result, _) = tail_with_clock(
        (path, 0, Some("herdr-session".into())),
        &tx,
        Some(token.clone()),
        || pane_alive(clock.elapsed.get(), &frames),
        options,
        &clock,
    )
    .unwrap();
    (result, frames.try_iter().collect())
}

fn terminal_frames(frames: &[StreamMessage]) -> Vec<String> {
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

/// A Herdr Codex read ends only on its own turn's record: never at the drain, an abort typed at its
/// end, a completion after a stop typed too; unnamed aborts and dead panes end nothing. Off: drain.
#[test]
fn a_herdr_codex_turn_ends_only_on_its_own_rollout_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let token = herdr_token(false);

    let aborted = dir.path().join("aborted.jsonl");
    let running = running_turn();
    std::fs::write(&aborted, &running).unwrap();
    let abort = event("turn_aborted", Some("t1"));
    let offset = (running.len() + abort.len()) as u64;
    let next_turn = event("task_started", Some("t2")) + &reply("next turn");
    let mut ending = Some(abort + &next_turn);
    let past_drain = RolloutTailOptions::default().terminal_drain + Duration::from_millis(600);
    let (result, frames) = read_rollout(&aborted, &token, true, |elapsed, frames| {
        if elapsed >= past_drain
            && let Some(ending) = ending.take()
        {
            assert!(
                terminal_frames(&frames.try_iter().collect::<Vec<_>>()).is_empty(),
                "past the drain a Herdr turn without its terminal is not done"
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

    let stopped = herdr_token(true);
    let completed = dir.path().join("completed.jsonl");
    std::fs::write(
        &completed,
        running_turn() + &event("task_complete", Some("t1")),
    )
    .unwrap();
    let (result, frames) = read_rollout(&completed, &stopped, true, |_, _| true);
    assert!(matches!(result, ReadOutputResult::Completed { .. }));
    assert_eq!(terminal_frames(&frames), ["native:Completed:partial"]);

    let unnamed = dir.path().join("unnamed.jsonl");
    std::fs::write(&unnamed, running_turn() + &event("turn_aborted", None)).unwrap();
    let mut checked_unnamed = false;
    let (result, frames) = read_rollout(&unnamed, &token, true, |elapsed, _| {
        checked_unnamed = elapsed >= Duration::from_millis(500);
        !checked_unnamed
    });
    assert!(checked_unnamed, "an unnamed abort ends nothing");
    assert!(matches!(result, ReadOutputResult::SessionDied { .. }));
    assert!(
        terminal_frames(&frames).is_empty(),
        "a dead pane is no terminal: {frames:?}"
    );

    let legacy = dir.path().join("legacy.jsonl");
    std::fs::write(&legacy, running_turn()).unwrap();
    let (result, frames) = read_rollout(&legacy, &token, false, |_, _| true);
    assert!(matches!(result, ReadOutputResult::Completed { .. }));
    assert_eq!(
        terminal_frames(&frames),
        ["done:partial"],
        "without settlement the drain still completes the turn"
    );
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

/// A Herdr reply takes a fallback body only from its own turn's completion, never another turn's.
#[test]
fn a_herdr_reply_never_takes_another_turns_fallback_body() {
    let dir = tempfile::tempdir().unwrap();
    let token = herdr_token(false);
    let complete = |turn: &str, text: &str| {
        record(
            json!({"type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn,
            "last_agent_message": text}}),
        )
    };
    let body = running_turn() + &complete("t0", "foreign answer") + &complete("t1", "own partial");
    let fallback = dir.path().join("fallback.jsonl");
    std::fs::write(&fallback, body).unwrap();
    let (result, frames) = read_rollout(&fallback, &token, true, |_, _| true);
    assert!(matches!(result, ReadOutputResult::Completed { .. }));
    assert_eq!(terminal_frames(&frames), ["native:Completed:own partial"]);
}

#[test]
fn herdr_terminal_body_applies_mirror_superset_and_append_once() {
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
        let token = herdr_token(false);
        let (result, frames) = read_rollout(&path, &token, true, |_, _| true);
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
    let token = herdr_token(false);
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
        let (read, frames) = read_rollout(&path, &token, true, |_, _| true);
        assert_eq!(read, ReadOutputResult::Completed { offset: end });
        assert_eq!(terminal_proof(&frames), (completed, end, body, error));
        let span = super::RolloutRecordDecoder::replay_herdr_turn(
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
    let (read, frames) = read_rollout(&path, &token, true, |_, _| true);
    assert_eq!(read, ReadOutputResult::Cancelled { offset: 0 });
    assert!(frames.is_empty());
}

#[test]
fn managed_codex_error_uses_bound_turn_and_stops_before_next_turn() {
    use crate::services::tui_prompt_dedupe as dedupe;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("managed-error.jsonl");
    let token = Arc::new(CancelToken::new());
    let logical = "AgentDesk-codex-terminal-error-managed";
    let prompt = "[User: test (ID: 42)] run one turn";
    let lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let reservation = dedupe::reserve_discord_handoff("codex", logical, prompt);
    let options = || RolloutTailOptions {
        tmux_session_name: Some(logical.into()),
        discord_origin_prompt: Some(prompt.into()),
        terminal_range_eligible: true,
        ..Default::default()
    };
    let completed = NativeTerminalKind::Completed;
    let error = CodexTurnError {
        message: "quota".into(),
        code: "usage_limit_exceeded".into(),
    };
    let previous = CodexTurnError {
        message: "old error".into(),
        code: error.code.clone(),
    };
    for (start, expected) in [(None, None), (Some("t0"), Some(&previous))] {
        let mut old =
            event("task_started", start) + &reply("old") + &quota(Some("t0"), &previous.message);
        if start.is_none() {
            old += &event("task_complete", None);
        }
        std::fs::write(&path, &old).unwrap();
        let (read, frames) =
            read_rollout_with_options(&path, &token, false, options(), |_, _| true);
        let end = old.len() as u64;
        assert_eq!(read, ReadOutputResult::Completed { offset: end });
        assert_eq!(terminal_proof(&frames), (completed, end, "old", expected));
    }

    let user = record(json!({"type": "response_item", "payload": {
        "type": "message", "role": "user",
        "content": [{"type": "input_text", "text": prompt}],
        "internal_chat_message_metadata_passthrough": {
            "turn_id": "t1", "create_time": chrono::Utc::now().timestamp_millis() as f64 / 1000.0,
        }
    }}));
    let accepted = event("task_started", Some("t1"))
        + &user
        + &reply("own")
        + &quota(Some("t0"), "foreign")
        + &quota(None, "anonymous")
        + &quota(Some("t1"), &error.message);
    let end = accepted.len() as u64;
    let all = accepted + &event("task_started", Some("t2")) + &reply("next turn");
    std::fs::write(&path, all).unwrap();
    let (read, frames) = read_rollout_with_options(&path, &token, false, options(), |_, _| true);
    assert_eq!(read, ReadOutputResult::Completed { offset: end });
    assert_eq!(
        terminal_proof(&frames),
        (completed, end, "own", Some(&error))
    );
    drop((reservation, lock));
}

#[test]
fn task_complete_error_stops_at_its_own_record_in_live_tail_and_herdr_replay() {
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
    let token = herdr_token(false);
    let (legacy, frames) = read_rollout(file.path(), &token, false, |_, _| true);
    assert!(matches!(legacy, ReadOutputResult::Completed { offset } if offset == end));
    assert!(matches!(
        frames.as_slice(),
        [StreamMessage::Error { message, stderr, .. }]
            if message.contains("Dec 13th, 2026 10:29 AM") && stderr == "usage_limit_exceeded"
    ));

    let (herdr, frames) = read_rollout(file.path(), &token, true, |_, _| true);
    assert!(matches!(herdr, ReadOutputResult::Completed { offset } if offset == end));
    assert!(matches!(
        frames.as_slice(),
        [StreamMessage::CodexTuiTerminalDone { complete_record_end, result, .. }]
            if *complete_record_end == end && result.is_empty()
    ));
    let replay = RolloutRecordDecoder::replay_herdr_turn(
        &mut file.reopen().unwrap(),
        0,
        fixture.len() as u64,
        &token,
    )
    .unwrap();
    assert_eq!(replay.end, end);
    assert_eq!(replay.error.unwrap().code, "usage_limit_exceeded");
    assert!(
        RolloutRecordDecoder::closed_own_herdr_turn(&mut file.reopen().unwrap(), 0, end).is_none()
    );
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
