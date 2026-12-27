use super::super::parser::hosted_terminal_tests::{event, hosted_token, reply, running_turn};
use super::*;

#[test]
fn completion_keeps_read_offset_ahead_of_accepted_records() {
    let earlier = event("task_complete", Some("t0"));
    let accepted = earlier.clone() + &running_turn() + &event("task_complete", Some("t1"));
    let later = event("task_started", Some("t2")) + &reply("next turn");
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), accepted.clone() + &later).unwrap();
    let (tx, _frames) = std::sync::mpsc::channel();
    let read = tail_rollout_file_from_offset(
        file.path(),
        earlier.len() as u64,
        None,
        tx,
        Some(hosted_token(false)),
        || true,
        None,
    )
    .unwrap();
    let offset = accepted.len() as u64;
    assert_eq!(read, ReadOutputResult::Completed { offset });
}
