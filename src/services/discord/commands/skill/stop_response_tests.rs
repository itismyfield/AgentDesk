use super::*;
use crate::services::discord::Data;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;

#[tokio::test]
async fn unlisted_skill_reaches_claude_and_codex_as_the_provider_skill_prompt() {
    use crate::services::discord::commands::slash_skill_for_test;
    use crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests;
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let channel = serenity::ChannelId::new(discord_mock::CHANNEL_ID);
    let previous = set_owner_wake_for_tests(channel, Some(std::sync::Arc::new(|| {})));
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        std::sync::Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        shared.settings.write().await.owner_user_id = Some(1);
        shared.core.lock().await.sessions.insert(
            channel,
            crate::services::discord::DiscordSession {
                session_id: None,
                memento_context_loaded: false,
                selector_generation: 0,
                memento_reflected: false,
                current_path: None,
                history: Vec::new(),
                pending_uploads: Vec::new(),
                cleared: false,
                channel_id: Some(channel.get()),
                channel_name: None,
                category_name: None,
                last_active: tokio::time::Instant::now(),
                worktree: None,
                born_generation: 0,
            },
        );
        let data = Data {
            shared,
            token: "unlisted-skill-test".into(),
            provider: provider.clone(),
        };
        slash_skill_for_test(
            &data,
            channel,
            serenity::UserId::new(1),
            discord_mock::DiscordMockState::new(),
            false,
        )
        .await;
        let prompt = build_provider_skill_prompt(&provider, "custody-check", "").unwrap();
        let accepted = crate::services::discord::health::queue_texts(&data.shared, channel.get());
        assert_eq!(accepted.await, [prompt]);
    }
    set_owner_wake_for_tests(channel, previous);
}
