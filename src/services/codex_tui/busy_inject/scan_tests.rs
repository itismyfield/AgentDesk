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

#[test]
fn plain_receipts_do_not_use_a_late_completed_alias_for_the_second_attempt() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.jsonl");
    fs::write(&path, "").unwrap();
    let framed = crate::services::claude_tui::busy_inject::frame(
        "discord",
        "720103",
        "ann",
        "ca720106",
        "same words",
    );
    let session = format!("canon-{}", uuid::Uuid::new_v4());
    let register = crate::services::tui_input::human_frame::history::register;
    register(("codex", &session, "ca720106", "720103"), &path, 0, &framed).unwrap();
    let response = |id: &str| serde_json::json!({"type":"response_item", "payload":{"type":"message", "role":"user", "id":id, "content":[{"type":"input_text", "text":framed}], "internal_chat_message_metadata_passthrough":{"turn_id":"target"}}});
    let completed = |id: &str| serde_json::json!({"type":"event_msg", "payload":{"type":"item_completed", "turn_id":"target", "item":{"type":"UserMessage", "id":id, "content":[{"type":"text", "text":framed}]}}});
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    let mut opening = response("unused-response-id");
    opening["payload"].as_object_mut().unwrap().remove("id");
    writeln!(file, "{opening}").unwrap();
    assert_eq!(submitted(&path, 0, "ca720106"), None);
    writeln!(file, "{}", completed("row-a")).unwrap();
    drop(file);
    assert_eq!(submitted(&path, 0, "ca720106"), Some(Some("target".into())));
    let second = fs::metadata(&path).unwrap().len();
    register(
        ("codex", &session, "ca720107", "720103"),
        &path,
        second,
        &framed,
    )
    .unwrap();
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file, "{}", completed("row-a")).unwrap();
    assert_eq!(
        submitted(&path, second, "ca720107"),
        None,
        "a late completion keeps the first attempt's native identity"
    );
    for has_id in [false, true] {
        let mut alias = response("response-alias");
        if !has_id {
            alias["payload"].as_object_mut().unwrap().remove("id");
        }
        writeln!(file, "{alias}").unwrap();
        assert_eq!(submitted(&path, second, "ca720107"), None);
    }
    let mut anonymous = completed("row-anonymous");
    anonymous["payload"]["item"]
        .as_object_mut()
        .unwrap()
        .remove("id");
    writeln!(file, "{anonymous}").unwrap();
    assert_eq!(submitted(&path, second, "ca720107"), None);
    for extra in [
        serde_json::json!({"type":"input_image", "image_url":"unexpected.png"}),
        serde_json::json!({"type":"tool_result", "text":""}),
        serde_json::json!({"type":"input_text", "text":null}),
    ] {
        let mut mixed = completed("row-mixed");
        mixed["payload"]["item"]["content"]
            .as_array_mut()
            .unwrap()
            .push(extra);
        writeln!(file, "{mixed}").unwrap();
        assert_eq!(submitted(&path, second, "ca720107"), None);
    }
    writeln!(file, "{opening}").unwrap();
    writeln!(file, "{}", completed("row-b")).unwrap();
    assert_eq!(
        submitted(&path, second, "ca720107"),
        Some(Some("target".into()))
    );
}
