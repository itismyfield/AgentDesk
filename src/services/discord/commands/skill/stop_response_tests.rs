use super::*;
use crate::services::discord::Data;
use crate::services::discord::admin_host_guard::tests::Recorder;
use crate::services::discord::commands::cancel_backstop_tests::invoke_real_slash_action;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;

#[tokio::test]
async fn stop_alias_matches_the_stop_owner_failure_reply() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let api = Recorder::start().await;
    let (_, gateway_url, gateway) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let ctx =
        discord_mock::serenity_context(format!("http://127.0.0.1:{}", api.port), gateway_url).await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.settings.write().await.owner_user_id = Some(1);
    let data = Data {
        shared,
        token: "stop-alias-test".into(),
        provider: ProviderKind::Antigravity,
    };
    let mut replies = Vec::new();
    for alias in [false, true] {
        api.take();
        let mut command = if alias {
            cmd_skill()
        } else {
            super::super::control::cmd_stop()
        };
        if alias {
            command.slash_action = Some(|ctx| {
                Box::pin(async move {
                    run_skill_slash_command(ctx.into(), "stop".into(), None)
                        .await
                        .expect("the alias action succeeds");
                    Ok(())
                })
            });
        }
        assert!(
            invoke_real_slash_action(
                &ctx,
                &data,
                serenity::ChannelId::new(648_502),
                serenity::UserId::new(1),
                command,
                if alias { "skill" } else { "stop" }
            )
            .await
        );
        let calls = api.take();
        let messages: Vec<String> = calls
            .iter()
            .filter_map(|call| {
                let (_, body) = call.split_once(' ')?.1.split_once(' ')?;
                let value: serde_json::Value = serde_json::from_str(body).ok()?;
                value["content"].as_str().map(str::to_owned)
            })
            .collect();
        assert_eq!(messages.len(), 1, "{calls:?}");
        replies.push(messages);
    }
    assert_eq!(replies[0], replies[1]);
    assert!(replies[0][0].contains("owner"));
    gateway.abort();
}

#[test]
fn discovered_agy_skill_remains_an_ordinary_slash_input() {
    for (args, expected) in [("", "/demo"), ("user text", "/demo user text")] {
        assert_eq!(
            build_provider_skill_prompt(&ProviderKind::Antigravity, "demo", args).unwrap(),
            expected
        );
    }
}

#[tokio::test]
async fn unlisted_skill_reaches_claude_and_codex_as_the_provider_skill_prompt() {
    use crate::services::discord::commands::slash_skill_for_test;
    use crate::services::discord::herdr_terminate::test_turn;
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let mut queued = Vec::new();
    let mut expected = Vec::new();
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let shared = crate::services::discord::make_shared_data_for_tests();
        shared.settings.write().await.owner_user_id = Some(1);
        let channel = serenity::ChannelId::new(discord_mock::CHANNEL_ID);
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
        test_turn::start(&shared, channel, 51, "unlisted-skill").await;
        let data = Data {
            shared: shared.clone(),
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
        let mailbox = crate::services::discord::mailbox_snapshot(&shared, channel).await;
        queued.push(
            mailbox
                .intervention_queue
                .iter()
                .map(|item| item.text.clone())
                .collect::<Vec<_>>(),
        );
        expected.push(vec![
            build_provider_skill_prompt(&provider, "custody-check", "").unwrap(),
        ]);
    }
    assert_eq!(queued, expected);
}
