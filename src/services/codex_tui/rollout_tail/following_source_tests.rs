use super::*;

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
