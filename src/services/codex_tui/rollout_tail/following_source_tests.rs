use super::*;
use serde_json::{Value, json};
use std::io::Write;
use std::sync::mpsc;

pub(in super::super) fn tail_with_clock<L: Into<PaneLiveness>>(
    location: (&Path, u64, Option<String>),
    sender: &Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    options: RolloutTailOptions,
    clock: &impl TailClock,
) -> Result<(ReadOutputResult, RolloutTailOutcome), String> {
    tail_source_with_clock(
        RolloutSource::Follow,
        location,
        sender,
        cancel_token,
        is_alive,
        options,
        clock,
    )
}

fn record(payload: Value) -> Value {
    json!({"type": "event_msg", "payload": payload})
}

fn text(body: &str) -> Value {
    json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": body}]}})
}

fn write_records(file: &mut tempfile::NamedTempFile, records: &[Value]) {
    for value in records {
        writeln!(file, "{value}").unwrap();
    }
    file.flush().unwrap();
}

fn run(
    file: &tempfile::NamedTempFile,
    origin: u64,
) -> (
    Result<(ReadOutputResult, RolloutTailOutcome), String>,
    Vec<StreamMessage>,
) {
    let (tx, rx) = mpsc::channel();
    let result = tail_fixed_recovery_rollout(
        file.reopen().unwrap().into(),
        file.path(),
        origin,
        Some("session".into()),
        "own".into(),
        tx,
        None,
    );
    (result, rx.into_iter().collect())
}

#[test]
fn completion_keeps_read_offset_ahead_of_accepted_records() {
    let path = Path::new("rollout.jsonl");
    let mut state = RolloutParseState {
        session_id: Some("session".into()),
        ..Default::default()
    };
    state.record(5);
    let (result, outcome) = completed(15, &state, 7, path);
    assert_eq!(result, ReadOutputResult::Completed { offset: 15 });
    assert_eq!(outcome.final_offset, 12);
    assert_eq!(outcome.rollout_path, path);
    assert_eq!(outcome.session_id.as_deref(), Some("session"));
}

#[test]
fn fixed_reader_ignores_quiet_deadline_and_pane_death() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    write_records(
        &mut file,
        &[text("own"), record(json!({"type": "composer_ready"}))],
    );
    let cancel = Arc::new(CancelToken::new());
    let cancel_later = cancel.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        cancel_later
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let (tx, rx) = mpsc::channel();
    let (result, _) = tail_source(
        RolloutSource::FixedOpened(file.reopen().unwrap().into()),
        (file.path(), 0, Some("session".into())),
        &tx,
        Some(cancel),
        || false,
        RolloutTailOptions {
            own_turn: Some("own".into()),
            terminal_drain: Duration::ZERO,
            assistant_response_deadline: Some(Duration::ZERO),
            pending_tool_call_deadline: Some(Duration::ZERO),
            ..Default::default()
        },
    )
    .unwrap();
    drop(tx);
    stopper.join().unwrap();
    assert!(matches!(result, ReadOutputResult::Cancelled { .. }));
    assert!(
        !rx.into_iter()
            .any(|m| matches!(m, StreamMessage::Done { .. }))
    );
}

#[test]
fn fixed_reader_abort_never_emits_success() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    write_records(
        &mut file,
        &[
            text("own"),
            record(json!({"type": "turn_aborted", "turn_id": "own"})),
        ],
    );
    let (result, messages) = run(&file, 0);
    assert!(result.unwrap_err().contains("aborted"));
    assert!(
        !messages
            .iter()
            .any(|m| matches!(m, StreamMessage::Done { .. }))
    );
}
