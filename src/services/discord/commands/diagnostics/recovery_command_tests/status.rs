use super::*;
use crate::services::chat::DiscordSession;

#[tokio::test]
async fn status_keeps_the_open_conversation_when_auto_is_enabled_pg() -> anyhow::Result<()> {
    use crate::db::agents::{insert_agent_channels_for_tests, set_auto_channel_mode};
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = crate::services::chat::host_teardown_fixture_test_host::shared_on(&pool).await;
    let channel = ChannelId::new(648_502);
    insert_agent_channels_for_tests(&pool, "status-auto", Some(&channel.to_string()), None).await;
    let mut session = DiscordSession::new(channel);
    session.session_id = Some("open-conversation".into());
    shared.core.lock().await.sessions.insert(channel, session);
    shared
        .overrides
        .model_overrides
        .insert(channel, "opus".into());
    shared
        .settings
        .write()
        .await
        .channel_effort_levels
        .insert(channel.to_string(), "high".into());

    set_auto_channel_mode(&pool, channel.get(), channel.get(), true).await?;
    let (summary, details) = build_status_report(&shared, &ProviderKind::Claude, channel).await;
    assert_eq!(detail(&details, SESSION_ID), "`open-conversation`");
    for line in [
        summary.environment.lines().next().unwrap(),
        detail(&details, "AI"),
    ] {
        assert!(line.to_ascii_lowercase().contains("opus"), "{line}");
        assert!(
            line.contains("high") && line.contains("다음 새 대화부터 오토"),
            "{line}"
        );
    }
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn status_shows_complete_session_cwd_and_missing_transcript() {
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = ChannelId::new(648_501);
    let sid = "session-with-more-than-twenty-four-characters";
    let cwd = dirs::home_dir()
        .unwrap()
        .join("status-test-workspace")
        .display()
        .to_string();
    shared.core.lock().await.sessions.insert(
        channel,
        DiscordSession {
            session_id: Some(sid.into()),
            memento_context_loaded: false,
            selector_generation: 0,
            memento_reflected: false,
            current_path: Some(cwd.clone()),
            history: Vec::new(),
            pending_uploads: Vec::new(),
            cleared: false,
            channel_id: Some(channel.get()),
            channel_name: None,
            category_name: None,
            last_active: tokio::time::Instant::now(),
            worktree: None,
            born_generation: shared.restart.current_generation,
        },
    );
    let (_, text) = build_status_report(&shared, &ProviderKind::Claude, channel).await;
    assert_eq!(detail(&text, SESSION_ID), format!("`{sid}`"));
    assert!(!text.contains("inflight"));
    assert_eq!(detail(&text, CWD), format!("`{cwd}`"));
    assert!(text.contains("transcript: `없음`"), "{text}");
    assert!(text.contains("- pane: `unknown`"), "{text}");
}

#[cfg(unix)]
#[tokio::test]
async fn status_uses_the_bound_runtime_session_and_transcript() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_prompt_dedupe::{
        TuiRuntimeBinding, register_launched_tmux_runtime_binding,
    };
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let channel = ChannelId::new(648_504);
    let name = "status-runtime-binding";
    crate::services::chat::host_defer_gate::tests::map_channel(&shared, channel, name).await;
    shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&channel)
        .unwrap()
        .session_id = Some("old-cache".into());
    let tmux = ProviderKind::Claude.build_tmux_session_name(name);
    let root = tempfile::tempdir().unwrap();
    let transcript = root.path().join("bound.jsonl");
    std::fs::write(&transcript, "").unwrap();
    register_launched_tmux_runtime_binding(
        &tmux,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: transcript.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some("live-bound-session-with-a-complete-identifier".into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    let (_, text) = build_status_report(&shared, &ProviderKind::Claude, channel).await;
    assert_eq!(
        detail(&text, SESSION_ID),
        "`live-bound-session-with-a-complete-identifier`"
    );
    assert!(text.contains("transcript: `있음`"), "{text}");
    assert!(text.contains(&transcript.display().to_string()));
}

#[cfg(unix)]
#[tokio::test]
async fn status_never_probes_tmux_by_name_without_a_stored_execution_pg() {
    use crate::services::chat::Data;
    use crate::services::chat::host_defer_gate::tests::{map_channel, postgres};
    use crate::services::chat::host_teardown_fixture_test_host::shared_on;
    use crate::services::chat::test_fixtures::recorder::Recorder;

    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    shared.settings.write().await.owner_user_id = Some(1);
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(1_479_671_303_930_000_001);
    let channel_name = "status-no-execution";
    map_channel(&shared, channel, channel_name).await;
    let api = Recorder::start().await;
    let data = Data {
        shared,
        token: "status-test".into(),
        provider,
    };
    let status = deferred_report(&api, &data, channel, "status").await;
    for field in ["채널 상태", "쉬는 중", "실행 컴퓨터", "자세히"] {
        assert!(status.contains(field), "{status}");
    }
    for hidden in [
        "namespace",
        "session_id",
        "cwd",
        "Channel Status",
        "pane:",
        "session_key",
    ] {
        assert!(!status.contains(hidden), "{status}");
    }
    let (_, details) = build_status_report(&data.shared, &data.provider, channel).await;
    assert!(
        details.contains("- 실행 노드: `실행 중인 세션이 없어요.`"),
        "{details}"
    );
    assert!(!details.contains("unsupported-host"), "{details}");
    assert_eq!(detail(&details, CWD), "`없음`");
    let health = build_health_report(&data.shared, &data.provider).await;
    assert!(!health.contains("- pane:"), "{health}");
    db.drop().await;
}
