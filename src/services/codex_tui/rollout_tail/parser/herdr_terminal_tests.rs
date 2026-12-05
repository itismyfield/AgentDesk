use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
use crate::services::agent_protocol::StreamMessage;
use crate::services::codex_tui::rollout_tail::{
    RolloutTailOptions,
    following_source::{TailClock, tests::tail_with_clock},
    tail_rollout_file_from_offset,
};
use crate::services::provider::{CancelToken, ProviderKind, ReadOutputResult};
use serde_json::json;
use std::cell::Cell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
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

/// The production Herdr reader on its own thread, where the settlement override is set as given.
fn spawn_tail(
    path: PathBuf,
    token: Arc<CancelToken>,
    settlement: bool,
    alive: Arc<AtomicBool>,
    sender: mpsc::Sender<StreamMessage>,
) -> JoinHandle<Result<ReadOutputResult, String>> {
    std::thread::spawn(move || {
        use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;
        HERDR_SETTLEMENT_OVERRIDE.set(settlement);
        let alive = move || alive.load(Ordering::SeqCst);
        tail_rollout_file_from_offset(&path, 0, Some("herdr-session"), sender, Some(token), alive)
    })
}

struct Tail {
    alive: Arc<AtomicBool>,
    frames: Receiver<StreamMessage>,
    reader: JoinHandle<Result<ReadOutputResult, String>>,
}

impl Tail {
    fn start_with(
        dir: &Path,
        name: &str,
        token: &Arc<CancelToken>,
        settlement: bool,
        body: String,
    ) -> Self {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        let alive = Arc::new(AtomicBool::new(true));
        let (tx, frames) = mpsc::channel();
        let reader = spawn_tail(path, token.clone(), settlement, alive.clone(), tx);
        Self {
            alive,
            frames,
            reader,
        }
    }

    /// Waits up to five seconds for the read to end, then reports the pane dead and collects it.
    fn finish(self) -> (ReadOutputResult, Vec<StreamMessage>) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !self.reader.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.alive.store(false, Ordering::SeqCst);
        let result = self.reader.join().unwrap().unwrap();
        (result, self.frames.try_iter().collect())
    }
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

struct FixtureClock {
    start: Instant,
    elapsed: Cell<Duration>,
    drain: Duration,
}

impl TailClock for FixtureClock {
    fn now(&self) -> Instant {
        self.start + self.elapsed.get()
    }

    fn sleep(&self, duration: Duration) {
        let elapsed = self.elapsed.get() + duration;
        assert!(
            elapsed <= crate::test_support::wait::WAIT_CAP,
            "rollout stopped making progress"
        );
        self.elapsed.set(elapsed);
    }
}

fn read_with_clock(
    path: &Path,
    token: &Arc<CancelToken>,
    settlement: bool,
    mut pane_alive: impl FnMut(&FixtureClock, &Receiver<StreamMessage>) -> bool,
) -> (ReadOutputResult, Vec<StreamMessage>, FixtureClock) {
    use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;
    let options = RolloutTailOptions::default();
    let clock = FixtureClock {
        start: Instant::now(),
        elapsed: Cell::new(Duration::ZERO),
        drain: options.terminal_drain,
    };
    let (tx, frames) = mpsc::channel();
    let before = HERDR_SETTLEMENT_OVERRIDE.replace(settlement);
    let result = tail_with_clock(
        (path, 0, Some("herdr-session".into())),
        &tx,
        Some(token.clone()),
        || pane_alive(&clock, &frames),
        options,
        &clock,
    );
    HERDR_SETTLEMENT_OVERRIDE.set(before);
    (result.unwrap().0, frames.try_iter().collect(), clock)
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
    let (result, frames, clock) = read_with_clock(&aborted, &token, true, |clock, frames| {
        if clock.elapsed.get() <= clock.drain {
            // Let the reader reach EOF again with the clock already past the drain.
            clock.sleep(clock.drain + Duration::from_millis(1));
            return true;
        }
        let Some(ending) = ending.take() else {
            return false;
        };
        assert!(
            terminal_frames(&frames.try_iter().collect::<Vec<_>>()).is_empty(),
            "past the drain a Herdr turn without its terminal is not done"
        );
        append(&aborted, &ending);
        true
    });
    assert!(
        clock.elapsed.get() > clock.drain,
        "the reader passed the drain"
    );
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
    let body = running_turn() + &event("task_complete", Some("t1"));
    std::fs::write(&completed, &body).unwrap();
    let (result, frames, _) = read_with_clock(&completed, &stopped, true, |_, _| false);
    assert_eq!(
        result,
        ReadOutputResult::Completed {
            offset: body.len() as u64
        }
    );
    assert_eq!(terminal_frames(&frames), ["native:Completed:partial"]);

    let unnamed = dir.path().join("unnamed.jsonl");
    let body = running_turn() + &event("turn_aborted", None);
    std::fs::write(&unnamed, &body).unwrap();
    let mut alive = true;
    let (result, frames, _) = read_with_clock(&unnamed, &token, true, |_, _| {
        std::mem::replace(&mut alive, false)
    });
    assert!(
        !alive,
        "an unnamed abort ends nothing while the pane is live"
    );
    assert_eq!(
        result,
        ReadOutputResult::SessionDied {
            offset: body.len() as u64
        }
    );
    assert!(
        terminal_frames(&frames).is_empty(),
        "a dead pane is no terminal: {frames:?}"
    );

    let legacy = dir.path().join("legacy.jsonl");
    std::fs::write(&legacy, &running).unwrap();
    let (result, frames, clock) = read_with_clock(&legacy, &token, false, |_, _| true);
    assert_eq!(
        result,
        ReadOutputResult::Completed {
            offset: running.len() as u64
        }
    );
    assert!(
        clock.elapsed.get() >= clock.drain,
        "settlement OFF used the same virtual drain"
    );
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
    let (result, frames) = Tail::start_with(dir.path(), "fallback", &token, true, body).finish();
    assert!(matches!(result, ReadOutputResult::Completed { .. }));
    assert_eq!(terminal_frames(&frames), ["native:Completed:own partial"]);
}
