use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
use crate::services::agent_protocol::StreamMessage;
use crate::services::codex_tui::rollout_tail::{
    RolloutTailOptions,
    following_source::{TailClock, tests::tail_with_clock},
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
        RolloutTailOptions::default(),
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
        ..
    }) = frames.last()
    else {
        panic!("the abort is the last frame: {frames:?}");
    };
    assert_eq!(*complete_record_end, offset);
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

    use crate::services::agent_protocol::{CodexTurnError, NativeTerminalKind};
    let message = "Usage limit reached. Try again at 2026-12-13T10:29:00+09:00.";
    let code = "usage_limit_exceeded";
    let quota = |turn: Option<&str>, message: &str, fallback: Option<&str>| {
        record(
            json!({"type": "event_msg", "payload": {"type": "task_complete",
            "turn_id": turn, "last_agent_message": fallback,
            "error": {"message": message, "codex_error_info": code}}}),
        )
    };
    let before = running_turn()
        + &quota(Some("t0"), "foreign error", Some("foreign fallback"))
        + &quota(None, "anonymous error", Some("anonymous fallback"));
    let expected = CodexTurnError {
        code: code.into(),
        message: message.into(),
    };
    for (ending, text, error) in [
        (
            quota(Some("t1"), message, Some("own partial")),
            "own partial",
            Some(&expected),
        ),
        (complete("t1", "normal partial"), "normal partial", None),
    ] {
        let accepted = before.clone() + &ending;
        let end = accepted.len() as u64;
        let bytes = accepted.clone() + &quota(Some("t2"), "later error", None);
        std::fs::write(&fallback, &bytes).unwrap();
        let (result, frames) = read_rollout(&fallback, &token, true, |_, _| true);
        assert_eq!(result, ReadOutputResult::Completed { offset: end });
        assert_eq!(
            terminal_frames(&frames),
            [format!("native:Completed:{text}")]
        );
        assert!(
            !frames
                .iter()
                .any(|frame| matches!(frame, StreamMessage::Error { .. }))
        );
        let Some(StreamMessage::CodexTuiTerminalDone {
            kind,
            error: actual,
            complete_record_end,
            ..
        }) = frames.last()
        else {
            panic!("{frames:?}");
        };
        assert_eq!(actual.as_ref(), error);
        let mut file = std::fs::File::open(&fallback).unwrap();
        let override_ =
            &crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;
        let was = override_.replace(true);
        let replay = super::RolloutRecordDecoder::replay_herdr_turn(
            &mut file,
            0,
            bytes.len() as u64,
            &token,
        );
        override_.set(was);
        let replay = replay.unwrap();
        assert_eq!(
            (
                replay.kind,
                replay.end,
                replay.error.as_ref(),
                replay.result.as_str()
            ),
            (*kind, *complete_record_end, error, text)
        );

        let (tx, rx) = mpsc::channel();
        let sender = super::RelaySuppressionSender::new(&tx, None);
        let mut state = super::RolloutParseState::default();
        let accept = super::RecordAcceptance::new(None).with_own_turn(Some("t1"), &mut state);
        for line in accepted.split_inclusive('\n') {
            assert_eq!(accept.accept_next_record(&state), super::NextRecord::Accept);
            state.record(line.len());
            super::process_rollout_line_bytes(line.as_bytes(), &sender, &mut state);
        }
        state.tmux_session_name = Some(LOGICAL.into());
        assert_eq!(
            super::native_turn_eof(
                &sender,
                &mut state,
                &fallback,
                (0, Some("nonce"), true),
                &accept
            ),
            Some(ReadOutputResult::Completed { offset: end })
        );
        let ordinary = rx.try_iter().collect::<Vec<_>>();
        let Some(StreamMessage::CodexTuiTerminalDone {
            kind: NativeTerminalKind::Completed,
            error: actual,
            complete_record_end,
            result,
            ..
        }) = ordinary.last()
        else {
            panic!("{ordinary:?}");
        };
        assert_eq!(
            (actual.as_ref(), *complete_record_end, result.as_str()),
            (error, end, text)
        );
        assert!(
            !ordinary
                .iter()
                .any(|frame| matches!(frame, StreamMessage::Error { .. }))
        );
    }
}
