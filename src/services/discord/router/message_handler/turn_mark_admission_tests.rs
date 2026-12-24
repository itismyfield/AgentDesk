use super::*;
use std::time::Duration;

async fn intake_at_provider(user_text: &str) -> String {
    crate::services::discord::health::test_support::install_runtime_ports_for_tests();
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _hosting = crate::services::provider_hosting::ForcedHosting::non_terminal("codex");
    let root = crate::config::runtime_root().unwrap();
    let config_path = root.join("turn-mark-fixture.yaml");
    std::fs::write(&config_path, "server: {}\ndata: {dir: data}\n").unwrap();
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &config_path,
    );
    let empty = serde_json::from_value(serde_json::json!({"server": {}, "agents": []})).unwrap();
    crate::services::tui_o::channel_policy::install(&empty).unwrap();
    let channel = ChannelId::new(7_030_872);
    let api = crate::services::discord::admin_host_guard::tests::Recorder::start().await;
    crate::services::discord::internal_api::init(api.port, None);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let own = Arc::get_mut(&mut shared).unwrap();
    own.provider = ProviderKind::Codex;
    own.api_port = api.port;
    shared.settings.write().await.provider = ProviderKind::Codex;
    crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, "").await;
    {
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.channel_name = Some("turn-mark-entry".into());
        session.current_path = Some(root.display().to_string());
        session.session_id = Some("mark-existing-session".into());
    }
    let (capture, submitted) = tokio::sync::oneshot::channel();
    *provider_dispatch::INPUT_PROMPT_PROBE.lock().unwrap() = Some((channel.get(), capture));
    let (entered, release) = hold_input_effect_for_tests(channel.get());
    let (completed, bridge_completed) = tokio::sync::oneshot::channel();
    *crate::services::discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
        .lock()
        .unwrap() = Some((channel, completed));
    let message = MessageId::new(channel.get() + 10);
    let request = IntakeRequest {
        intake_outbox_id: None,
        channel_id: channel,
        user_msg_id: message,
        source_message_ids: Vec::new(),
        busy_followup_retry_user_msg_id: message,
        request_owner: UserId::new(7),
        request_owner_name: "owner".into(),
        user_text: user_text.into(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: TurnKind::Foreground,
        prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
        preserve_on_cancel: false,
    };
    let wait = Duration::from_secs(20);
    tokio::time::timeout(
        wait,
        execute_intake_turn_core(&api.http, &shared, "", request, Vec::new()),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(wait, entered)
        .await
        .expect("the actual intake reached the provider effect")
        .unwrap();
    let submitted = tokio::time::timeout(wait, submitted)
        .await
        .unwrap()
        .unwrap();
    release.send(()).unwrap();
    tokio::time::timeout(wait, bridge_completed)
        .await
        .unwrap()
        .unwrap();
    shared.mailboxes.remove_fixture_for_test(channel);
    pool.close().await;
    db.drop().await;
    submitted.prompt
}

#[tokio::test]
async fn intake_turn_delivers_1900_korean_chars_without_truncation() {
    if !crate::services::discord::admin_host_guard::tests::api_child(concat!(
        "services::discord::router::message_handler::turn_mark_admission_tests::",
        "intake_turn_delivers_1900_korean_chars_without_truncation"
    )) {
        return;
    }
    let expected_body = format!("{}__TAIL_MARKER__", "가".repeat(1885));
    assert_eq!(expected_body.chars().count(), 1900);
    let prompt = intake_at_provider(&expected_body).await;
    assert!(
        prompt.contains(&expected_body),
        "{} bytes reached the provider",
        prompt.len()
    );
    assert!(prompt.contains("__TAIL_MARKER__"));
    assert!(!prompt.contains("... [truncated]"));
}
