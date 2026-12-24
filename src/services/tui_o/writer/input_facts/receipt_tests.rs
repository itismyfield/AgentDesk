//! What a queued input's receipt and a close leave for the carried-turn close to read.

use std::io::Write;

use serde_json::{Value, json};

use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::{file_identity, stat};

fn reader(root: &tempfile::TempDir) -> (std::path::PathBuf, InputFacts) {
    let path = root.path().join("parent.jsonl");
    std::fs::write(&path, "").unwrap();
    let (dev, ino) = file_identity(&stat::path(&path).unwrap());
    let binding = SourceBinding {
        channel_id: 7_533_001,
        provider: ShadowProvider::Claude,
        source: SourceId {
            session_id: "parent".into(),
            path: path.clone(),
            dev,
            ino,
        },
    };
    (path.clone(), InputFacts::open(binding).unwrap())
}

fn append(path: &std::path::Path, records: &[Value]) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for record in records {
        writeln!(file, "{record}").unwrap();
    }
}

fn user(id: &str, text: &str) -> Value {
    json!({"type":"user", "uuid":id, "message":{"content":text}})
}

fn idle() -> Value {
    json!({"type":"system", "subtype":"turn_duration"})
}

fn enqueue(text: &str) -> Value {
    json!({"type":"queue-operation", "operation":"enqueue", "content":text})
}

fn queued_command(text: &str) -> Value {
    json!({"type":"attachment", "attachment":{"type":"queued_command", "prompt":text,
        "commandMode":"prompt", "origin":{"kind":"human"}, "humanTurn":true}})
}

fn assistant(text: &str) -> Value {
    json!({"type":"assistant", "uuid":"u-answer", "apiBlockIndex":0,
        "message":{"id":"answer", "content":[{"type":"text","text":text}]}})
}

fn queue(operation: &str, content: Option<&str>, reason: Option<&str>) -> Value {
    let mut record = json!({"type":"queue-operation", "operation":operation});
    if let Some(content) = content {
        record["content"] = json!(content);
    }
    if let Some(reason) = reason {
        record["reason"] = json!(reason);
    }
    record
}

fn closed_with(rows: &[Value]) -> InputFacts {
    let root = tempfile::tempdir().unwrap();
    let (path, mut facts) = reader(&root);
    append(&path, rows);
    facts.poll(u64::MAX).unwrap();
    facts
}

fn notification(body: &str) -> Value {
    json!({"type":"attachment", "attachment":{"type":"queued_command", "prompt":body,
        "commandMode":"task-notification", "origin":{"kind":"task-notification"}}})
}

/// A background task's notification Claude queued is consumed by its own drain mid-turn, or by the
/// meta row that opens its turn: neither leaves it owed.
#[test]
fn a_queued_notification_is_settled_by_its_own_drain() {
    let note = "<task-notification>done</task-notification>";
    let drained = [
        user("a", "first"),
        enqueue(note),
        queue("remove", Some(note), Some("absorbed_mid_turn")),
        notification(note),
        queue("dequeue", None, None),
        idle(),
    ];
    assert!(!closed_with(&drained).pending_receipt());
    let meta = json!({"type":"user", "isMeta":true, "origin":{"kind":"task-notification"},
        "message":{"content":note}});
    let own_turn = [
        user("a", "first"),
        enqueue(note),
        idle(),
        queue("dequeue", None, None),
        meta,
        assistant("handled"),
        idle(),
    ];
    assert!(!closed_with(&own_turn).pending_receipt());
}

/// A meta row inside an already open turn runs one queued input with its body; of two queued with
/// the same body, as plain text and as a text block, in either order, the other stays owed.
#[test]
fn a_meta_row_inside_an_open_turn_runs_one_queued_input_with_its_body() {
    let note = "<task-notification>done</task-notification>";
    let meta = json!({"type":"user", "isMeta":true, "origin":{"kind":"task-notification"},
        "message":{"content":note}});
    let alone = closed_with(&[user("a", "first"), enqueue(note), meta.clone(), idle()]);
    assert_eq!((alone.pending_receipt(), alone.owed_inputs()), (false, 0));
    let human = enqueue(note);
    let queued_note = json!({"type":"queue-operation", "operation":"enqueue",
        "content":[{"type":"text", "text":note}]});
    for (first, second) in [(human.clone(), queued_note.clone()), (queued_note, human)] {
        let both = closed_with(&[user("a", "first"), first, second, meta.clone(), idle()]);
        assert_eq!(both.owed_inputs(), 1);
    }
}

/// An input Claude absorbed mid-turn, and the command it writes for it, tie no other queued input
/// to that turn; Claude writes no dequeue for an absorption.
#[test]
fn an_absorption_ties_no_other_input_to_its_turn() {
    let rows = [
        user("a", "first"),
        enqueue("b"),
        enqueue("c"),
        queue("remove", Some("b"), Some("absorbed_mid_turn")),
        queued_command("b"),
        idle(),
        assistant("a turn that names no input"),
        idle(),
    ];
    let facts = closed_with(&rows);
    assert!(
        facts.pending_receipt(),
        "c is not tied to that turn by b's dequeue"
    );
    assert_eq!(facts.owed_inputs(), 1);
}

/// An absorption with no command settles its input with its turn and takes no later dequeue; a
/// command Claude does write for it runs no other input with the same body.
#[test]
fn an_absorbed_input_settles_with_its_turn_without_a_command() {
    let absorbed = |text: &str| queue("remove", Some(text), Some("absorbed_mid_turn"));
    let rows = [
        user("a", "first"),
        enqueue("b"),
        absorbed("b"),
        idle(),
        enqueue("c"),
        queue("dequeue", None, None),
        user("u-c", "another session sent c"),
        assistant("handled"),
        idle(),
    ];
    let facts = closed_with(&rows);
    assert_eq!((facts.pending_receipt(), facts.owed_inputs()), (false, 0));
    let twin = [
        user("a", "first"),
        enqueue("b"),
        enqueue("b"),
        absorbed("b"),
        queued_command("b"),
        idle(),
    ];
    assert_eq!(
        closed_with(&twin).owed_inputs(),
        1,
        "the second b still waits"
    );
}

/// One input's command and absorption rows pair in either file order; twins with the same body
/// stay two inputs, also when a reader is rebuilt between the two rows.
#[test]
fn an_inputs_command_and_absorption_pair_in_either_order() {
    let absorbed = || queue("remove", Some("b"), Some("absorbed_mid_turn"));
    let orders = [
        [absorbed(), queued_command("b")],
        [queued_command("b"), absorbed()],
    ];
    for [first, second] in orders {
        let head = [user("a", "first"), enqueue("b"), enqueue("b")];
        let one = [&head[..], &[first.clone(), second.clone(), idle()]].concat();
        assert_eq!(closed_with(&one).owed_inputs(), 1, "the twin still waits");
        let both = [
            &head[..],
            &[first.clone(), second.clone(), first.clone(), second.clone()],
        ]
        .concat();
        assert_eq!(
            closed_with(&[&both[..], &[idle()]].concat()).owed_inputs(),
            0
        );
        let root = tempfile::tempdir().unwrap();
        let (path, mut early) = reader(&root);
        append(&path, &[&head[..], std::slice::from_ref(&first)].concat());
        early.poll(u64::MAX).unwrap();
        append(&path, &[second.clone(), idle()]);
        early.poll(u64::MAX).unwrap();
        let rebuilt = closed_with(&one);
        assert_eq!((early.owed_inputs(), rebuilt.owed_inputs()), (1, 1));
    }
}

/// An absorption read after a close is taken into the turn it opens: owed until that turn runs.
#[test]
fn an_absorption_after_a_close_is_owed_until_its_turn_opens() {
    let rows = [
        user("a", "first"),
        idle(),
        enqueue("b"),
        queue("remove", Some("b"), Some("absorbed_mid_turn")),
    ];
    let facts = closed_with(&rows);
    assert_eq!((facts.pending_receipt(), facts.owed_inputs()), (true, 1));
    let next = [
        user("u-b", "a notification turn"),
        assistant("handled"),
        idle(),
    ];
    let ran = closed_with(&[&rows[..], &next[..]].concat());
    assert_eq!((ran.pending_receipt(), ran.owed_inputs()), (false, 0));
}

#[test]
fn a_dequeue_pairs_only_with_one_adjacent_exact_prompt_across_polls() {
    for (pending, busy, prompt, owed) in [
        (vec!["lost", "answer", "later"], false, "answer", 1),
        (vec!["lost", "answer", "later"], true, "answer", 1),
        (
            vec!["lost", "answer", "later"],
            true,
            "<pasted_content id=\"abcd\">\nanswer\n</pasted_content id=\"abcd\">",
            1,
        ),
        (vec!["lost", "answer", "answer"], false, "answer", 2),
        (vec!["answer", "answer", "later"], false, "answer", 2),
        (vec!["lost", " answer ", "later"], false, "answer", 2),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (path, mut facts) = reader(&root);
        let first = pending[0];
        let mut rows: Vec<_> = pending.into_iter().map(enqueue).collect();
        if busy {
            rows.insert(0, user("previous", "ongoing"));
        }
        rows.push(queue("dequeue", None, None));
        append(&path, &rows);
        facts.poll(u64::MAX).unwrap();
        assert_eq!(facts.owed_inputs(), 3);
        append(&path, &[user("right", prompt), idle()]);
        facts.poll(u64::MAX).unwrap();
        assert_eq!(facts.owed_inputs(), owed);
        append(
            &path,
            &[queue("remove", Some(first), Some("delivered_to_agent"))],
        );
        facts.poll(u64::MAX).unwrap();
        assert_eq!(facts.owed_inputs(), owed - usize::from(first == "answer"));
    }
}

#[test]
fn busy_dequeue_fallback_settles_one_matching_prompt() {
    let trimmed = closed_with(&[
        user("previous", "ongoing"),
        enqueue("lost"),
        enqueue(" answer "),
        queue("dequeue", None, None),
        user("right", "answer"),
        idle(),
        queue("remove", Some("lost"), Some("delivered_to_agent")),
    ]);
    let duplicate = closed_with(&[
        user("previous", "ongoing"),
        enqueue("lost"),
        enqueue("answer"),
        enqueue("answer"),
        queue("dequeue", None, None),
        user("right", "answer"),
        idle(),
    ]);
    assert_eq!(
        (
            trimmed.pending_receipt(),
            trimmed.owed_inputs(),
            duplicate.owed_inputs()
        ),
        (false, 0, 2)
    );
}
