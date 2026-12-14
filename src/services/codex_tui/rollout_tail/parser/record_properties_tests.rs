use std::io::BufReader;

use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};
use serde_json::{Value, json};

use super::RolloutRecordDecoder;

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
