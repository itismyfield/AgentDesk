use super::*;

fn compact_command_name_first_stub() -> &'static str {
    "<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args></command-args>"
}

fn local_control_prompt(tmux: &str, body: &str, entry_id: &str) -> ObservedTuiPrompt {
    ObservedTuiPrompt {
        hosted_source: None,
        provider: "claude".to_string(),
        tmux_session_name: tmux.to_string(),
        prompt: body.to_string(),
        source_event_id: Some(entry_id.to_string()),
        observed_at: chrono::Utc::now(),
        ssh_direct_observation_generation:
            crate::services::tui_prompt_dedupe::SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED,
        hook_prompt_id: None,
        native_turn_id: None,
        steer_echo: false,
    }
}

#[test]
fn local_slash_control_note_path_dedupes_and_seals_dropped_half() {
    let sess = format!("local-control-note-path-{:p}", &0u8 as *const u8);
    let raw = local_control_prompt(&sess, "/compact", "compact-half-a");
    let envelope = local_control_prompt(&sess, compact_command_name_first_stub(), "compact-half-b");

    assert!(
        prepare_local_only_slash_control_note(&raw, "/compact").is_some(),
        "the first transcript half must render one Discord marker"
    );
    assert!(
        prepare_local_only_slash_control_note(&envelope, "/compact").is_none(),
        "the near-simultaneous envelope half must not render a second marker"
    );
    assert_eq!(
        crate::services::tui_prompt_dedupe::observe_prompt_by_tmux_with_entry_id_at(
            "claude",
            &sess,
            compact_command_name_first_stub(),
            Some("compact-half-b"),
            chrono::Utc::now(),
        ),
        crate::services::tui_prompt_dedupe::PromptObservation::SuppressedReplayedEntry,
        "the dropped half must be sealed against watermark-reset replay"
    );

    let loop_prompt = local_control_prompt(&sess, "/loop", "loop-entry");
    assert!(
        prepare_local_only_slash_control_note(&loop_prompt, "/loop").is_some(),
        "different command kinds must remain independent"
    );
}

#[cfg(unix)]
mod codex_direct_owner_tests;

#[cfg(unix)]
#[tokio::test]
async fn one_child_edits_its_card_and_only_group_results_get_a_summary_pg() {
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::{
        subagent_card::fixtures,
        test_fixtures::{discord_http::MockDiscord, rest_for_test},
    };
    use crate::services::tui_prompt_dedupe as dedupe;
    use serde_json::json;
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let shared = make_shared_data_for_tests_with_storage(Some(db.connect_and_migrate().await));
    let channel = ChannelId::new(7340976);
    let mock = MockDiscord::start_with(Arc::new(|method, _| {
        (method.as_str() == "GET").then(|| {
            (
                200,
                json!({"id":7340976,"type":0,"guild_id":"42","name":"test"}),
            )
        })
    }))
    .await;
    let _rest = rest_for_test(mock.http.clone());
    let at = chrono::Utc::now();
    let launch = json!({"timestamp":at,"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tool"}]},
        "toolUseResult":{"status":"async_launched","agentId":"child","description":"Scout"}});
    let single = r#"<task-notification><task-id>child</task-id><tool-use-id>tool</tool-use-id><status>completed</status><summary>Agent "Scout" completed</summary><result>done</result></task-notification>"#;
    let end = json!({"timestamp":at,"type":"user","uuid":"done","origin":{"kind":"task-notification"},"message":{"content":single}});
    let path = root.path().join("parent.jsonl");
    std::fs::write(&path, format!("{launch}\n{end}\n")).unwrap();
    let session = "claude-single-task-notice";
    dedupe::register_tmux_runtime_binding(
        session,
        dedupe::TuiRuntimeBinding::claude(path.display().to_string(), None, 0),
    );
    fixtures::observe_for_tests(shared.clone(), channel, &path, at)
        .unwrap()
        .await
        .unwrap();
    let group = single.replace("completed", "failed").replace(
        "</result>",
        "</result><usage><agent-count>2</agent-count></usage>",
    );
    for (id, raw) in [("done", single), ("group", &group)] {
        let prompt = local_control_prompt(session, raw, id);
        let class = InjectedPromptClass::TaskNotificationEvent;
        let event = task_notification_prompt::observe(&prompt, channel, class).unwrap();
        task_notification_prompt::deliver_notification(&shared, &prompt, channel, class, &event)
            .await;
    }
    let writes = mock.every_write();
    fixtures::forget_observation_for_tests(
        channel,
        &path,
        crate::domain::ids::MessageId::new(900001),
    );
    dedupe::clear_tmux_runtime_binding(session);
    drop(shared);
    db.drop().await;
    assert_eq!(writes.len(), 3, "{writes:?}");
    assert!(writes[0].starts_with("POST ") && writes[0].contains("진행 중"));
    assert!(writes[1].starts_with("PATCH ") && writes[1].contains("완료"));
    assert!(
        writes[2].starts_with("POST ") && writes[2].contains("에이전트 2명"),
        "{writes:?}"
    );
    assert!(writes[1].contains(r#"### 하위 작업\nScout\n"#));
    assert!(writes[2].contains(r#"### 작업 집계\n에이전트 실패 · Scout"#));
}
