use super::*;

fn enqueue_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) {
    let entry = StatusPanelOrphanEntry::stranded(panel_msg_id);
    let _ = upsert_entry_in_root(root, provider, token_hash, channel_id, entry);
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
fn legacy_id_files_load_as_stranded_entries() {
    let root = tempfile::tempdir().expect("tempdir");
    let root = root.path();
    let provider = ProviderKind::Claude;
    let token = "tok";
    let path = channel_file_path_in_root(root, &provider, token, 100);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, "[5001,5002]").expect("legacy ids");

    let entries = load_channel_in_root(root, &provider, token, 100);

    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .all(|entry| entry.kind == StatusPanelOrphanKind::Stranded)
    );
    assert_eq!(
        entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        vec![5001, 5002]
    );
}

#[test]
fn retired_kinds_stay_inert_without_blocking_new_subagent_cards() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let store = runtime_store::discord_status_panel_orphans_root().unwrap();
    let path = channel_file_path_in_root(&store, &ProviderKind::Claude, "tok", 100);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        r#"[{"id":5000,"kind":"pending_bind","turn_identity":null,"pending_bind_drain_cycles":1},
            {"id":5001,"kind":"native_placeholder"},{"id":5002,"kind":"subagent_card"}]"#,
    )
    .unwrap();

    record_subagent_card("tok", 100, 5003, None);

    assert_eq!(subagent_cards("tok"), [(100, 5002), (100, 5003)]);
    let kept: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(kept[0]["kind"], "pending_bind");
    assert_eq!(kept[1]["kind"], "native_placeholder");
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

#[test]
fn drain_committed_delete_emits_relay_delete() {
    let _guard = crate::services::observability::test_runtime_lock();
    crate::services::observability::reset_for_tests();

    let ok: Result<(), serenity::Error> = Ok(());
    emit_orphan_drain_delete(
        &ProviderKind::Codex,
        4242,
        9001,
        &ok,
        terminal_delete_outcome(&ok).unwrap(),
    );

    let events = crate::services::observability::events::recent(50);
    let event = events
        .iter()
        .find(|event| event.event_type == "relay_delete")
        .expect("relay_delete should be in the recent ring");
    assert_eq!(event.channel_id, Some(4242));
    assert_eq!(event.payload["message_id"], 9001);
    assert_eq!(event.payload["source"], "status_panel_orphan_store_drain");
    assert_eq!(event.payload["operation_kind"], "delete_nonterminal");
    assert_eq!(event.payload["outcome"], "committed");
    assert_eq!(event.payload["status"], "committed");
}

#[tokio::test]
async fn archived_thread_delete_drains_once_without_consuming_other_rejections() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;

    const CHANNEL: u64 = 977_401;
    const PANEL: u64 = 977_402;
    for (status, code, cleared) in [(400, 50083, true), (400, 50035, false), (401, 50083, false)] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _boot =
            crate::services::tui_o::cutover::test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let token = &shared.token_hash;
        let root = runtime_store::discord_status_panel_orphans_root().unwrap();
        let entry = StatusPanelOrphanEntry::stranded(PANEL);
        upsert_entry_in_root(&root, &provider, token, CHANNEL, entry).unwrap();
        let discord = MockDiscord::start_with(Arc::new(move |method, _| {
            if method.as_str() == "DELETE" {
                return Some((
                    status,
                    serde_json::json!({"code": code, "message": "Thread is archived"}),
                ));
            }
            None
        }))
        .await;
        let deletes = || {
            discord
                .calls_for(CHANNEL)
                .iter()
                .filter(|call| {
                    call.starts_with("DELETE") && call.ends_with(&format!("/messages/{PANEL}"))
                })
                .count()
        };
        let (count, events) = crate::services::observability::events::test_capture::capture_async(
            drain(&discord.http, &shared, &provider, token),
        )
        .await;
        assert_eq!(count, usize::from(cleared));
        let event = events
            .iter()
            .find(|event| {
                event.event_type == "relay_delete" && event.payload["message_id"] == PANEL
            })
            .unwrap();
        assert_eq!(
            event.payload["outcome"],
            if cleared { "thread_archived" } else { "failed" }
        );
        assert_eq!(deletes(), 1);
        assert_eq!(is_queued(&provider, token, CHANNEL, PANEL), !cleared);
        assert_eq!(drain(&discord.http, &shared, &provider, token).await, 0);
        assert_eq!(deletes(), if cleared { 1 } else { 2 });
    }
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
    assert_eq!(source.clone().outcome("알 수 없음"), Some("알 수 없음"));
    assert_eq!(source.outcome("완료"), Some("완료"));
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
        resumed: false,
        launched,
    };
    assert_eq!(source.clone().outcome("완료"), Some("완료"));
    writeln!(parent, "{}", json!({"timestamp":launched + Duration::seconds(1),"type":"user",
        "uuid":"waiting","origin":{"kind":"task-notification"},
        "message":{"content":"<task-notification><task-id>child</task-id><tool-use-id>launch</tool-use-id><status>completed</status><summary>Agent is waiting on its own background work</summary></task-notification>"}})).unwrap();
    assert_eq!(source.outcome("완료"), Some("알 수 없음"));
}
