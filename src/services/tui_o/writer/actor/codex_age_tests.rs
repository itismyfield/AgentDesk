use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use serde_json::{Value, json};

const SESSION: &str = "019a5f47-28b5-7000-8000-000000000001";
const AT: &str = "2026-09-27T00:00:00.123456789Z";

fn header() -> Value {
    json!({"type":"session_meta","payload":{
        "id":SESSION,"cwd":"/work/project","source":"cli"
    }})
}

fn row(kind: &str, payload: Value) -> Value {
    json!({"type":kind,"timestamp":AT,"payload":payload})
}

fn message() -> Value {
    row(
        "response_item",
        json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"answer"}]}),
    )
}

fn native(root: &Path, head: &Value, rows: &[Value]) -> Cursor {
    let mut bytes = Vec::new();
    for row in std::iter::once(head).chain(rows.iter()) {
        serde_json::to_writer(&mut bytes, row).unwrap();
        bytes.push(b'\n');
    }
    let path = root.join(format!("rollout-2026-09-27T00-00-00-{SESSION}.jsonl"));
    std::fs::write(&path, &bytes).unwrap();
    Cursor {
        source: source_id_for(SESSION, &path).unwrap(),
        captured_through: bytes.len() as u64,
        prefix_hash: hex::encode(Sha256::digest(&bytes)),
        retired: false,
        transition_cleanup: None,
    }
}

fn age(cursor: &Cursor, root: &Path) -> Option<SystemTime> {
    last_dialogue_for(cursor, ShadowProvider::Codex, Some(root))
}

fn at(raw: &str) -> SystemTime {
    SystemTime::from(
        DateTime::parse_from_rfc3339(raw)
            .unwrap()
            .with_timezone(&Utc),
    )
}

#[test]
fn automatic_codex_age_real_native_mirrors_and_terminal_fallback_are_pure() {
    let fixture = include_str!("../../../../../tests/fixtures/codex_busy_inject/model_turn.jsonl");
    let rows: Vec<Value> = fixture
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let root = tempfile::tempdir().unwrap();
    let cursor = native(root.path(), &header(), &rows);
    let before = std::fs::read(&cursor.source.path).unwrap();
    assert_eq!(
        age(&cursor, root.path()),
        Some(at("2026-10-08T22:01:20.789Z"))
    );
    assert_eq!(std::fs::read(&cursor.source.path).unwrap(), before);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn automatic_codex_age_operating_rollout_016x_activity_is_known_and_maximal() {
    let fixture =
        include_str!("../../../../../tests/fixtures/codex_retention/activity_rollout_016x.jsonl");
    let mut rows: Vec<Value> = fixture
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    rows[0]["payload"]["id"] = json!(SESSION);
    rows[0]["payload"]["session_id"] = json!(SESSION);
    for row in &mut rows {
        if row["payload"].get("thread_id").is_some() {
            row["payload"]["thread_id"] = json!(SESSION);
        }
    }
    let root = tempfile::tempdir().unwrap();
    let cursor = native(root.path(), &rows[0], &rows[1..]);
    assert_eq!(
        age(&cursor, root.path()),
        Some(at("2026-10-01T00:00:11Z")),
        "[ba:r2:operating_activity] all native non-header activity contributes"
    );
    let last = age(&cursor, root.path());
    let exact = at("2026-10-01T00:00:11Z") + Duration::from_secs(7 * 24 * 60 * 60);
    assert!(!old_enough(last, exact - Duration::from_nanos(1)));
    assert!(old_enough(last, exact));
    assert!(old_enough(last, exact + Duration::from_nanos(1)));
}
