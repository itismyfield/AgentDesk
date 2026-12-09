use super::*;
use crate::services::discord::DiscordSession;
use crate::services::discord::inflight::{InflightTurnState, save_inflight_state_create_new};
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

#[tokio::test]
async fn status_shows_complete_session_cwd_and_missing_transcript() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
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
    let text = build_status_report(&shared, &ProviderKind::Claude, channel).await;
    assert!(text.contains(&format!("session_id: `{sid}`")), "{text}");
    assert!(text.contains(&format!("cwd: `{cwd}`")), "{text}");
    assert!(text.contains("transcript: `없음`"), "{text}");
}

#[cfg(unix)]
#[tokio::test]
async fn status_uses_the_bound_runtime_session_and_transcript() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_prompt_dedupe::{
        TuiRuntimeBinding, register_launched_tmux_runtime_binding,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(648_504);
    let name = "status-runtime-binding";
    crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, name).await;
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
    let text = build_status_report(&shared, &ProviderKind::Claude, channel).await;
    assert!(
        text.contains("session_id: `live-bound-session-with-a-complete-identifier`"),
        "{text}"
    );
    assert!(text.contains("transcript: `있음`"), "{text}");
    assert!(text.contains(&transcript.display().to_string()));
}

#[tokio::test]
async fn inflight_report_truncates_session_id_at_utf8_boundary() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;

    for (channel_id, session_id, expected_id) in [
        (
            648_505,
            "12345678901234567890한글",
            "12345678901234567890한...",
        ),
        (
            648_506,
            "123456789012345678901234",
            "123456789012345678901234",
        ),
        (
            648_507,
            "1234567890123456789012345",
            "123456789012345678901234...",
        ),
    ] {
        let state = InflightTurnState::new(
            provider.clone(),
            channel_id,
            Some("session-id-test".into()),
            1,
            2,
            3,
            "saved prompt".into(),
            Some(session_id.into()),
            None,
            None,
            None,
            42,
        );
        save_inflight_state_create_new(&state).expect("save inflight turn");

        let text = build_inflight_report(&shared, &provider, ChannelId::new(channel_id)).await;
        for line in [
            "- this channel: `saved`",
            "- offset: `42`",
            &format!("- session_id: `{expected_id}`"),
            "- placeholder_msg: `3`",
            "- user_text: `saved prompt`",
        ] {
            assert!(text.lines().any(|actual| actual == line), "{text}");
        }
        assert!(
            text.contains(&format!("- `session-id-test` (`{channel_id}`)")),
            "{text}"
        );
    }
}
