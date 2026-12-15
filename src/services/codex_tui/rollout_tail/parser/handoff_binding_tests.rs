//! The handoff tail's own origin record binds its Discord turn; every other user record is
//! judged by the turn it names itself.
use super::*;
use crate::services::tui_prompt_dedupe::{self as dedupe, ObservedTuiPrompt};
use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use serde_json::json;
use std::io::BufReader;

const TMUX: &str = "AgentDesk-codex-handoff-parser";
const ORIGIN: &str = "[User: probe (ID: 5845)] discord prompt";
const INPUT: &str = "typed into the discord turn";

fn event(kind: &str, turn: &str) -> Value {
    json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn}})
}

/// A user record as codex-cli 0.160 writes it; `None` drops that metadata field.
fn user(text: &str, turn: Option<&str>, created: Option<chrono::DateTime<chrono::Utc>>) -> Value {
    let mut meta = serde_json::Map::new();
    if let Some(turn) = turn {
        meta.insert("turn_id".into(), json!(turn));
    }
    if let Some(created) = created {
        meta.insert(
            "create_time".into(),
            json!(created.timestamp_millis() as f64 / 1000.0),
        );
    }
    let mut payload = json!({"type": "message", "role": "user",
        "content": [{"type": "input_text", "text": text}]});
    if !meta.is_empty() {
        payload["internal_chat_message_metadata_passthrough"] = Value::Object(meta);
    }
    json!({"type": "response_item", "payload": payload})
}

fn now() -> Option<chrono::DateTime<chrono::Utc>> {
    Some(chrono::Utc::now())
}

/// A Discord handoff reserved as production does before submit, and its tail's parse state.
struct Handoff {
    state: RolloutParseState,
    observed: tokio::sync::broadcast::Receiver<ObservedTuiPrompt>,
    seen: Vec<ObservedTuiPrompt>,
    _guard: dedupe::HandoffGuard,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Handoff {
    fn new() -> Self {
        let lock = dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        dedupe::reset_state_for_tests();
        let guard = dedupe::reserve_discord_handoff("codex", TMUX, ORIGIN);
        dedupe::record_discord_originated_prompt("codex", TMUX, ORIGIN);
        let state = RolloutParseState {
            tmux_session_name: Some(TMUX.to_string()),
            discord_origin_prompt: Some(ORIGIN.to_string()),
            ..RolloutParseState::default()
        };
        Self {
            state,
            observed: dedupe::subscribe_observed_prompts(),
            seen: Vec::new(),
            _guard: guard,
            _lock: lock,
        }
    }

    fn read(&mut self, records: &[Value]) {
        for record in records {
            decode_rollout_record(record, &mut self.state);
        }
    }

    /// `(steer_echo, native turn)` of each event published for `prompt` so far.
    fn published(&mut self, prompt: &str) -> Vec<(bool, Option<String>)> {
        while let Ok(event) = self.observed.try_recv() {
            self.seen.push(event);
        }
        self.seen
            .iter()
            .filter(|event| event.tmux_session_name == TMUX && event.prompt == prompt)
            .map(|event| (event.steer_echo, event.native_turn_id.clone()))
            .collect()
    }
}

fn echo(turn: &str) -> Vec<(bool, Option<String>)> {
    vec![(true, Some(turn.to_string()))]
}

fn owned(turn: &str) -> Vec<(bool, Option<String>)> {
    vec![(false, Some(turn.to_string()))]
}

#[test]
fn an_input_in_the_discord_turn_is_only_echoed() {
    let mut handoff = Handoff::new();
    handoff.read(&[
        event("task_started", "t1"),
        user(ORIGIN, Some("t1"), now()),
        user(INPUT, Some("t1"), now()),
    ]);
    assert_eq!(handoff.published(INPUT), echo("t1"));
    assert!(handoff.published(ORIGIN).is_empty());
}

/// A resumed tail reads an earlier submission of the same text first: it stays suppressed
/// and leaves the origin for this submission's own record.
#[test]
fn an_earlier_record_of_the_origin_text_does_not_take_the_origin() {
    let mut handoff = Handoff::new();
    let earlier = Some(chrono::Utc::now() - chrono::TimeDelta::minutes(5));
    handoff.read(&[
        event("task_started", "t0"),
        user(ORIGIN, Some("t0"), earlier),
        event("task_complete", "t0"),
    ]);
    assert!(handoff.state.discord_origin_prompt.is_some());
    handoff.read(&[
        event("task_started", "t1"),
        user(ORIGIN, Some("t1"), now()),
        user(INPUT, Some("t1"), now()),
        event("task_complete", "t1"),
        user("later input", Some("t2"), now()),
    ]);
    assert!(handoff.state.discord_origin_prompt.is_none());
    assert!(handoff.published(ORIGIN).is_empty());
    assert_eq!(handoff.published(INPUT), echo("t1"));
    assert_eq!(handoff.published("later input"), owned("t2"));
}

fn field_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(|number| json!(number)),
        proptest::collection::vec(any::<char>(), 0..=12)
            .prop_map(|chars| Value::String(chars.into_iter().collect())),
    ];
    leaf.prop_recursive(4, 16, 3, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..=3).prop_map(Value::Array),
            (inner.clone(), inner).prop_map(|(left, right)| json!({"left":left,"right":right})),
        ]
    })
}

fn append_line(wire: &mut Vec<u8>, record: &Value) {
    serde_json::to_writer(&mut *wire, record).unwrap();
    wire.push(b'\n');
}

fn completed(wire: &[u8], buffer: usize) -> Result<String, String> {
    RolloutRecordDecoder::from_reader(BufReader::with_capacity(buffer, wire))?.completed_response()
}

#[test]
fn codex_rollout_jsonl_requires_a_readable_terminal_and_round_trips_the_body() {
    let cases = (
        proptest::collection::vec(any::<char>(), 0..=28),
        prop_oneof![8 => Just(1usize), 2 => Just(32), 1 => Just(256)],
        1usize..=64,
        field_value(),
        proptest::collection::vec(any::<u8>(), 0..=96),
    );
    TestRunner::new(ProptestConfig {
        cases: 128,
        rng_seed: RngSeed::Fixed(8803),
        failure_persistence: None,
        max_shrink_iters: 128,
        ..Default::default()
    })
    .run(&cases, |(characters, copies, buffer, field, suffix)| {
        let text = format!(
            "한글🙂\n\r\0\t{}",
            characters.into_iter().collect::<String>()
        )
        .repeat(copies);
        let start =
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"fixture-turn"}});
        let body = json!({"type":"response_item","payload":{
            "type":"message","role":"assistant","content":[{"type":"output_text","text":&text}]
        }});
        let terminal = json!({"type":"event_msg","payload":{
            "type":"task_complete","turn_id":"fixture-turn","last_agent_message":[&field]
        }});

        let mut wire = Vec::new();
        append_line(&mut wire, &start);
        append_line(&mut wire, &terminal);
        prop_assert!(completed(&wire, buffer).is_err());

        wire.clear();
        append_line(&mut wire, &start);
        append_line(&mut wire, &body);
        prop_assert!(completed(&wire, buffer).is_err());

        append_line(&mut wire, &terminal);
        prop_assert_eq!(completed(&wire, buffer), Ok(text.clone()));
        prop_assert_eq!(completed(&wire[..wire.len() - 1], buffer), Ok(text));
        let incomplete = &wire[..wire.len() - 2];
        prop_assert!(completed(incomplete, buffer).is_err());
        prop_assert_eq!(completed(incomplete, buffer), completed(incomplete, 8192));

        wire.extend_from_slice(&[0xf0, 0x9f]);
        wire.extend(suffix);
        prop_assert!(completed(&wire, buffer).is_err());
        prop_assert_eq!(completed(&wire, buffer), completed(&wire, 8192));
        Ok(())
    })
    .unwrap_or_else(|error| panic!("seed=8803 {error}"));
}
