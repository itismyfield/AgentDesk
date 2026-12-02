use super::*;
use std::fs::{self, OpenOptions};
use std::io::Write;

const BLOCK: u64 = 64 * 1024;

fn event(payload: Value) -> String {
    format!(
        "{}\n",
        serde_json::json!({"type":"event_msg","payload":payload})
    )
}
fn started(turn: &str) -> String {
    event(serde_json::json!({"type":"task_started","turn_id":turn,"root_turn_id":turn}))
}
fn item(turn: &str, kind: &str) -> String {
    event(serde_json::json!({"type":"item_completed","turn_id":turn,"item":{"type":kind}}))
}
fn model(turn: &str) -> String {
    started(turn)
        + &format!(
            "{}\n",
            serde_json::json!({"type":"turn_context","payload":{"turn_id":turn,"sandbox_policy":{"type":"danger-full-access"}}})
        )
        + &item(turn, "UserMessage")
}
fn ended(turn: &str) -> String {
    event(serde_json::json!({"type":"task_complete","turn_id":turn}))
}
fn temporary(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rollout.jsonl");
    fs::write(&path, contents).unwrap();
    (directory, path)
}
fn append(path: &Path, contents: &str) {
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(contents.as_bytes())
        .unwrap();
}
fn pad_to(path: &Path, total: u64) {
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    let opening = b"{\"type\":\"padding\",\"payload\":{\"text\":\"";
    let closing = b"\"}}\n";
    let mut remaining =
        total - file.metadata().unwrap().len() - (opening.len() + closing.len()) as u64;
    file.write_all(opening).unwrap();
    let block = vec![b'x'; BLOCK as usize];
    while remaining > 0 {
        let len = remaining.min(BLOCK) as usize;
        file.write_all(&block[..len]).unwrap();
        remaining -= len as u64;
    }
    file.write_all(closing).unwrap();
}

#[test]
fn nine_megabyte_open_turn_reads_past_the_old_fixed_tail() {
    let (_dir, path) = temporary(&model("long"));
    pad_to(&path, 9 * 1024 * 1024);
    let read = read_turn_detail(&path).unwrap();
    assert_eq!(read.verdict, TurnVerdict::KnownModelTurn("long".into()));
    assert_eq!(read.bytes_read, 9 * 1024 * 1024);
}

/// Only the latest turn's own complete or abort is its end; another turn's end, an unnamed or
/// unreadable record, a torn last line or a rollout with no start proves none.
#[test]
fn a_native_end_is_only_the_latest_turns_own() {
    let abort = |turn: &str| event(serde_json::json!({"type":"turn_aborted","turn_id":turn}));
    let unnamed = event(serde_json::json!({"type":"task_complete"}));
    let unrooted = event(serde_json::json!({"type":"task_started","turn_id":"t"}));
    let meta = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"s\"}}\n";
    let cases = [
        ("open", model("t"), NativeEnd::Open),
        ("own complete", model("t") + &ended("t"), NativeEnd::Ended),
        ("own abort", model("t") + &abort("t"), NativeEnd::Ended),
        (
            "others' ends",
            model("t") + &ended("u") + &abort("u"),
            NativeEnd::Open,
        ),
        ("unnamed end", model("t") + &unnamed, NativeEnd::Unknown),
        (
            "unnamed, then own",
            model("t") + &unnamed + &ended("t"),
            NativeEnd::Ended,
        ),
        (
            "malformed, then own",
            model("t") + "{torn\n" + &ended("t"),
            NativeEnd::Unknown,
        ),
        (
            "unrooted start",
            unrooted.clone() + &ended("t"),
            NativeEnd::Unknown,
        ),
        (
            "unrooted, then a start",
            unrooted + &model("u"),
            NativeEnd::Open,
        ),
        (
            "torn new start",
            model("t") + &ended("t") + &started("u")[..30],
            NativeEnd::Unknown,
        ),
        ("meta only", meta.to_string(), NativeEnd::NoStart),
        ("empty", String::new(), NativeEnd::NoStart),
        (
            "an end with no start",
            meta.to_string() + &ended("t"),
            NativeEnd::NoStart,
        ),
    ];
    for (case, contents, expected) in cases {
        let (_dir, path) = temporary(&contents);
        assert_eq!(read_native_end(&path), expected, "{case}");
    }
}
