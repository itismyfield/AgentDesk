use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;

fn cursor(dir: &std::path::Path, bytes: &[u8]) -> Cursor {
    let path = dir.join("transcript.jsonl");
    std::fs::write(&path, bytes).unwrap();
    Cursor {
        source: source_id_for("session", &path).unwrap(),
        captured_through: bytes.len() as u64,
        prefix_hash: hex::encode(Sha256::digest(bytes)),
        retired: false,
        transition_cleanup: None,
    }
}

fn timestamp(raw: &str) -> SystemTime {
    SystemTime::from(
        DateTime::parse_from_rfc3339(raw)
            .unwrap()
            .with_timezone(&Utc),
    )
}

#[test]
fn automatic_age_reads_captured_claude_rows_and_uses_the_latest_dialogue() {
    let fixture = include_str!(
        "../../../../../tests/fixtures/hook_payload/claude-2.1.283.transcript-shapes.jsonl"
    );
    let mut bytes = Vec::new();
    for line in fixture.lines() {
        let captured: serde_json::Value = serde_json::from_str(line).unwrap();
        serde_json::to_writer(&mut bytes, &captured["record"]).unwrap();
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(
        b"{\"type\":\"queue-operation\",\"timestamp\":\"2026-10-23T00:00:00Z\"}\n",
    );
    let dir = tempfile::tempdir().unwrap();
    let cursor = cursor(dir.path(), &bytes);
    let fingerprint = Fingerprint::path(&cursor.source).unwrap();
    assert!(matches!(
        claude_age(&cursor, &fingerprint),
        ClaudeAge::Dialogue(last) if last == timestamp("2026-09-27T12:06:35.524Z")
    ));
    assert_eq!(std::fs::read(&cursor.source.path).unwrap(), bytes);
}
