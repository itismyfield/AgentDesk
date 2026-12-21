use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::spool::{Cursor, source_key};

#[test]
fn o_reads_only_a_cursor_its_own_bind_would_continue() {
    let _root = TestRuntimeRootGuard::new();
    let channel = 7_503;
    let id = "11111111-1111-4111-8111-111111111111";
    let source = |session: &str, dev: u64, ino: u64| SourceId {
        session_id: session.into(),
        path: Path::new("/tmp/claude/resumed.jsonl").to_path_buf(),
        dev,
        ino,
    };
    let resumed = source(id, 1, 2);
    assert_eq!(o_reads(channel, &resumed), Ok(false), "no store");
    let root = crate::config::runtime_root().unwrap();
    let cursors = root
        .join("o_store")
        .join(channel.to_string())
        .join("cursor");
    std::fs::create_dir_all(&cursors).unwrap();
    assert_eq!(o_reads(channel, &resumed), Ok(false), "no cursor");
    let store = |stored: &SourceId| {
        let cursor = Cursor {
            source: stored.clone(),
            captured_through: 10,
            prefix_hash: "00".into(),
            retired: false,
            transition_cleanup: None,
        };
        let file = cursors.join(format!("{}.json", source_key(stored)));
        std::fs::write(&file, serde_json::to_vec(&cursor).unwrap()).unwrap();
        file
    };
    let file = store(&resumed);
    assert_eq!(o_reads(channel, &resumed), Ok(true));
    assert_eq!(
        o_reads(channel, &source(id, 9, 2)),
        Ok(true),
        "a renumbered dev"
    );
    assert_eq!(
        o_reads(channel, &source(id, 1, 3)),
        Ok(false),
        "another file"
    );
    assert_eq!(o_reads(channel + 1, &resumed), Ok(false), "another channel");
    std::fs::write(&file, "{").unwrap();
    assert!(o_reads(channel, &resumed).is_err(), "torn cursor");
    std::fs::remove_file(&file).unwrap();
    let empty = store(&source("", 1, 2));
    assert_eq!(
        o_reads(channel, &resumed),
        Ok(true),
        "stored with an empty session"
    );
    let other_empty = store(&source("", 5, 2));
    assert!(o_reads(channel, &resumed).is_err(), "two candidates");
    std::fs::remove_file(&empty).unwrap();
    std::fs::remove_file(&other_empty).unwrap();
    store(&source(id, 1, 2));
    store(&source(id, 5, 2));
    assert!(
        o_reads(channel, &resumed).is_err(),
        "two stored variants of one file"
    );
}

#[test]
fn resumed_start_matches_only_the_successor_native_id_and_context() {
    use crate::services::claude_tui::hook_server::{HookEvent, HookEventKind};
    use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
    let session = "00000000-0000-4000-8000-000000000053";
    let old = "00000000000000000000000000000001";
    let next = "00000000000000000000000000000002";
    let context: BindingContext = serde_json::from_value(serde_json::json!({
        "schema": 1, "provider": "claude", "created_at": chrono::Utc::now(),
        "execution_nonce": old, "tmux_session": "AgentDesk-claude-resume-start",
        "channel_id": 7503, "owner_runtime_root": "/fixture", "host": "test-node",
        "expected_native_session_id": session, "launch_mode": "resume"
    }))
    .unwrap();
    let mut event = HookEvent {
        provider: "claude".into(),
        session_id: session.into(),
        kind: HookEventKind::SessionStart,
        payload: serde_json::json!({"source":"resume"}),
        original_context: Some(context),
        ..Default::default()
    };
    assert!(!resumed_start(&event, session, next));
    event.original_context.as_mut().unwrap().execution_nonce = next.into();
    event.payload["source"] = "startup".into();
    assert!(!resumed_start(&event, session, next));
    event.payload["source"] = "resume".into();
    assert!(resumed_start(&event, session, next));
}
