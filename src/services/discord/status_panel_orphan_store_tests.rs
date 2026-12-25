use super::*;

fn enqueue_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) {
    let entry = StatusPanelOrphanEntry {
        subagent: None,
        id: panel_msg_id,
        kind: StatusPanelOrphanKind::SubagentCard,
    };
    let _ = upsert_entry_in_root(root, provider, token_hash, channel_id, entry);
}

fn load_pending_in_root(root: &Path, provider: &ProviderKind, token_hash: &str) -> Vec<(u64, u64)> {
    load_pending_entries_in_root(root, provider, token_hash)
        .into_iter()
        .map(|(channel_id, entry)| (channel_id, entry.id))
        .collect()
}

#[test]
fn enqueue_is_idempotent_and_removable() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Codex;
    let token = "tok";
    enqueue_in_root(root, &provider, token, 100, 5001);
    enqueue_in_root(root, &provider, token, 100, 5001);
    enqueue_in_root(root, &provider, token, 100, 5002);
    let mut pending = load_pending_in_root(root, &provider, token);
    pending.sort();
    assert_eq!(pending, vec![(100, 5001), (100, 5002)]);

    remove_in_root(root, &provider, token, 100, 5001);
    assert_eq!(
        load_pending_in_root(root, &provider, token),
        vec![(100, 5002)]
    );

    remove_in_root(root, &provider, token, 100, 5002);
    assert!(load_pending_in_root(root, &provider, token).is_empty());
}

#[test]
fn subagent_card_record_keeps_its_kind_on_disk() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let store = runtime_store::discord_status_panel_orphans_root().unwrap();
    record_subagent_card("tok", 100, 5003, None);
    let path = channel_file_path_in_root(&store, &ProviderKind::Claude, "tok", 100);
    let kept: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(kept, json!([{"id": 5003, "kind": "subagent_card"}]));
}

#[test]
fn enqueue_skips_zero_ids_and_scopes_by_token() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Claude;
    enqueue_in_root(root, &provider, "tok2", 0, 5001);
    enqueue_in_root(root, &provider, "tok2", 100, 0);
    assert!(load_pending_in_root(root, &provider, "tok2").is_empty());

    enqueue_in_root(root, &provider, "bot_a", 100, 5001);
    enqueue_in_root(root, &provider, "bot_b", 100, 6001);
    assert_eq!(
        load_pending_in_root(root, &provider, "bot_a"),
        vec![(100, 5001)]
    );
    assert_eq!(
        load_pending_in_root(root, &provider, "bot_b"),
        vec![(100, 6001)]
    );
}

fn recovered(source: &SubagentSource, fallback: &'static str) -> Option<&'static str> {
    Cursor {
        offset: Some(source.offset),
        ..Cursor::default()
    }
    .advance(source)
    .map(|p| p.status.unwrap_or(fallback))
}

#[test]
fn subagent_card_recovery_does_not_use_new_run_notice_to_reopen_old_card() {
    use chrono::{Duration, Utc};
    use std::io::Write;
    let mut parent = tempfile::NamedTempFile::new().unwrap();
    let launched = Utc::now() - Duration::seconds(5);
    let source = SubagentSource {
        parent: parent.path().to_path_buf(),
        agent: "child".into(),
        tool: "old-tool".into(),
        offset: 0,
        origin: None,
        resumed: false,
        launched,
    };
    let at = launched + Duration::seconds(1);
    writeln!(
        parent,
        "{}",
        json!({"timestamp":at,"type":"user",
        "message":{"content":[{"type":"tool_result","tool_use_id":"new-tool"}]},
        "toolUseResult":{"success":true,"resumedAgentId":"child"}})
    )
    .unwrap();
    writeln!(parent, "{}", json!({"timestamp":at + Duration::seconds(1),"type":"user",
        "uuid":"new-run-failure","origin":{"kind":"task-notification"},
        "message":{"content":"<task-notification><task-id>child</task-id><status>failed</status><summary>Agent failed</summary></task-notification>"}})).unwrap();
    assert_eq!(recovered(&source, "알 수 없음"), Some("알 수 없음"));
    assert_eq!(recovered(&source, "완료"), Some("완료"));
}

#[test]
fn stale_provisional_child_completion_does_not_outvote_a_parent_wait() {
    use chrono::{Duration, Utc};
    use std::io::Write;
    let mut parent = tempfile::NamedTempFile::new().unwrap();
    let launched = Utc::now() - Duration::hours(25);
    let source = SubagentSource {
        parent: parent.path().to_owned(),
        agent: "child".into(),
        tool: "launch".into(),
        offset: 0,
        origin: None,
        resumed: false,
        launched,
    };
    assert_eq!(recovered(&source, "완료"), Some("완료"));
    writeln!(parent, "{}", json!({"timestamp":launched + Duration::seconds(1),"type":"user",
        "uuid":"waiting","origin":{"kind":"task-notification"},
        "message":{"content":"<task-notification><task-id>child</task-id><tool-use-id>launch</tool-use-id><status>completed</status><summary>Agent is waiting on its own background work</summary></task-notification>"}})).unwrap();
    assert_eq!(recovered(&source, "완료"), Some("알 수 없음"));
}
