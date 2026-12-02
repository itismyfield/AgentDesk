use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use serde_json::json;

#[test]
fn automatic_codex_age_uses_maximum_activity_time_including_metadata_and_empty_terminal() {
    const SESSION: &str = "019a5f47-28b5-7000-8000-000000000001";
    const OLD: &str = "2026-09-26T00:00:00Z";
    const RECENT: &str = "2026-10-23T00:00:00Z";
    let root = tempfile::tempdir().unwrap();
    let path = root
        .path()
        .join(format!("rollout-activity-{SESSION}.jsonl"));
    let header = json!({
        "type": "session_meta",
        "payload": {"id": SESSION, "cwd": "/work/project", "source": "cli"}
    });
    let old_tail = json!({"type": "event_msg", "timestamp": OLD,
        "payload": {"type": "user_message", "message": "older activity"}});
    let recent: SystemTime = DateTime::parse_from_rfc3339(RECENT).unwrap().into();
    let now = recent + Duration::from_secs(24 * 60 * 60);

    for activity in [
        json!({"type": "turn_context", "timestamp": RECENT, "payload": {}}),
        json!({"type": "event_msg", "timestamp": RECENT,
            "payload": {"type": "task_complete", "last_agent_message": null}}),
    ] {
        let bytes = format!("{header}\n{activity}\n{old_tail}\n");
        std::fs::write(&path, bytes.as_bytes()).unwrap();
        let cursor = Cursor {
            source: source_id_for(SESSION, &path).unwrap(),
            captured_through: bytes.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(bytes.as_bytes())),
            retired: false,
            transition_cleanup: None,
        };
        let last = last_dialogue_for(&cursor, ShadowProvider::Codex, Some(root.path()));
        assert_eq!(last, Some(recent), "{activity}");
        assert!(young(last, now));
        assert!(!old_enough(last, now));
    }
}
