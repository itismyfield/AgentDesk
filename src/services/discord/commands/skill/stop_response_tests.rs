use super::*;
use crate::commands::cancel_backstop_tests::{ActionTransport, invoke_real_stop_action};
use crate::domain::ids::{ChannelId, UserId};
use crate::services::chat::Data;
use crate::services::chat::terminal::relay_e2e::discord_mock;

#[tokio::test]
async fn stop_alias_matches_the_stop_owner_failure_reply() {
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    shared.settings.write().await.owner_user_id = Some(1);
    let data = Data {
        shared,
        token: "stop-alias-test".into(),
        provider: ProviderKind::Antigravity,
    };
    let mut replies = Vec::new();
    for alias in [false, true] {
        let transport = ActionTransport::new(discord_mock::DiscordMockState::new()).await;
        assert!(
            invoke_real_stop_action(
                &transport.ctx,
                &data,
                ChannelId::new(648_502),
                UserId::new(1),
                alias
            )
            .await
            .unwrap()
        );
        let messages = transport.followup_contents();
        assert_eq!(messages.len(), 1);
        replies.push(messages);
    }
    assert_eq!(replies[0], replies[1]);
    assert_eq!(
        replies[0][0],
        "중지 요청을 담당 컴퓨터에 전달하지 못했어요. 잠시 후 다시 시도해 주세요."
    );
}

#[test]
fn discovered_agy_skill_remains_an_ordinary_slash_input() {
    for (provider, no_args, with_args) in [
        (
            ProviderKind::Claude,
            "Execute the skill `/demo` now. Use the Skill tool with skill=\"demo\". Read files under `references/` only if the skill points to them or you need extra detail.",
            "Execute the skill `/demo` with arguments: user text\nUse the Skill tool with skill=\"demo\", args=\"user text\". Read files under `references/` only if the skill points to them or you need extra detail.",
        ),
        (
            ProviderKind::Codex,
            "Use the local Codex skill `/demo` now. Load its `SKILL.md` first, follow it exactly, and read files under `references/` only when the skill points to them or you need them.",
            "Use the local Codex skill `/demo` now with this user request: user text\nLoad its `SKILL.md` first, adapt it to the request, and read files under `references/` only when the skill points to them or you need them.",
        ),
        (ProviderKind::Antigravity, "/demo", "/demo user text"),
    ] {
        for (args, expected) in [("", no_args), ("user text", with_args)] {
            assert_eq!(
                build_provider_skill_prompt(&provider, "demo", args).unwrap(),
                expected
            );
        }
    }
    for name in ["claude", "codex", "antigravity", "unknown"] {
        for args in ["", "user text"] {
            assert_eq!(
                build_provider_skill_prompt(&ProviderKind::Unsupported(name.into()), "demo", args),
                Err(format!(
                    "{name}이 설치되어 있지 않아 스킬을 실행할 수 없어요."
                ))
            );
        }
    }
}

#[tokio::test]
async fn unlisted_skill_reaches_claude_and_codex_as_the_provider_skill_prompt() {
    use crate::commands::cancel_backstop_tests::slash_skill_for_test;
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let channel = ChannelId::new(discord_mock::CHANNEL_ID);
    let previous = set_owner_wake_for_tests(channel, Some(std::sync::Arc::new(|| {})));
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let mut shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        std::sync::Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        shared.settings.write().await.owner_user_id = Some(1);
        shared.core.lock().await.sessions.insert(
            channel,
            crate::services::chat::DiscordSession {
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
            UserId::new(1),
            discord_mock::DiscordMockState::new(),
            false,
        )
        .await;
        let prompt = build_provider_skill_prompt(&provider, "custody-check", "").unwrap();
        let accepted = crate::services::chat::status::queue_texts(&data.shared, channel.get());
        assert_eq!(accepted.await, [prompt]);
    }
    set_owner_wake_for_tests(channel, previous);
}

#[tokio::test]
async fn listed_and_unlisted_skills_both_queue_while_a_turn_runs() {
    use crate::commands::cancel_backstop_tests::slash_skill_for_test;
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let channel = ChannelId::new(discord_mock::CHANNEL_ID);
    let previous = set_owner_wake_for_tests(channel, Some(std::sync::Arc::new(|| {})));
    let mut shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    std::sync::Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Claude;
    shared.settings.write().await.owner_user_id = Some(1);
    shared.core.lock().await.sessions.insert(
        channel,
        crate::services::chat::DiscordSession {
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
    assert!(
        crate::services::chat::mailbox_ops::mailbox_try_start_turn(
            &shared,
            channel,
            std::sync::Arc::new(crate::services::provider::CancelToken::new()),
            UserId::new(1),
            crate::domain::ids::MessageId::new(discord_mock::CHANNEL_ID + 900),
        )
        .await
    );
    assert!(crate::services::chat::mailbox_probe::channel_runs_turn(&shared, channel).await);
    let data = Data {
        shared,
        token: "busy-skill-test".into(),
        provider: ProviderKind::Claude,
    };
    let prompt = build_provider_skill_prompt(&ProviderKind::Claude, "custody-check", "").unwrap();
    let mock = discord_mock::DiscordMockState::new();
    let mut expected = Vec::new();
    for registered in [true, false] {
        slash_skill_for_test(&data, channel, UserId::new(1), mock.clone(), registered).await;
        expected.push(prompt.clone());
        let queued = crate::services::chat::status::queue_texts(&data.shared, channel.get()).await;
        assert_eq!(queued, expected, "listed: {registered}");
    }
    set_owner_wake_for_tests(channel, previous);
}
