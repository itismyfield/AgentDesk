use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
use crate::services::discord::commands::{cmd_thinking, cmd_tool_call};
use crate::services::tui_o::cutover::{record_thread_child, test_override};
use crate::services::tui_o::store::tool_card_switch::{Level, ToolCardSwitch as Display};

async fn invoke(
    transport: &ActionTransport,
    data: &Data,
    channel: u64,
    name: &str,
    action: &str,
) -> Option<String> {
    let command = match name {
        "tool-call" => cmd_tool_call(),
        "thinking" => cmd_thinking(),
        _ => unreachable!(),
    };
    let choice = command.parameters[0]
        .choices
        .iter()
        .position(|c| c.name == action)
        .unwrap();
    let answered = invoke_real_slash_action_with_options(
        &transport.ctx,
        data,
        serenity::ChannelId::new(channel),
        serenity::UserId::new(42),
        command,
        name,
        json!([{"name":"action","type":4,"value":choice}]),
    )
    .await;
    let replies = std::mem::take(&mut *transport.replies.lock().unwrap());
    assert_eq!(replies.len(), usize::from(answered));
    let reply = replies.first()?;
    assert_eq!(reply["type"], 4);
    assert_eq!(
        reply["data"]["flags"].as_u64().unwrap() & 64 != 0,
        action == "status"
    );
    Some(reply["data"]["content"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn claude_and_codex_save_public_toggles_and_report_private_status_metadata() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::claude_and_codex_save_public_toggles_and_report_private_status_metadata"
    )) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::new();
    let transport = ActionTransport::new(discord_mock::DiscordMockState::new()).await;
    for (parent, provider, kind) in [
        (101, ProviderKind::Claude, Some(ClaudeTui)),
        (201, ProviderKind::Codex, Some(CodexTui)),
        (301, ProviderKind::Antigravity, None),
    ] {
        let _boot = match kind {
            Some(kind) => test_override::force_channels(&[(parent, kind)]),
            None => crate::services::discord::catch_up::classification_order_tests::agy_boot(
                parent, "book",
            ),
        };
        let _hosts = kind.is_none().then(|| {
            crate::config::session_hosts::force_for_test(Some("book"), &[(parent, "book")])
        });
        let data = Data {
            shared: crate::services::discord::make_shared_data_for_tests(),
            token: String::new(),
            provider,
        };
        let thread = parent + 1;
        let mut payload = discord_mock::guild_channel_json(thread, "child");
        payload["type"] = json!(11);
        payload["parent_id"] = json!(parent.to_string());
        record_thread_child(&serde_json::from_value(payload).unwrap(), true);
        data.shared.settings.write().await.owner_user_id = Some(42);
        for channel in [parent, thread] {
            let call = async |name, action| {
                invoke(&transport, &data, channel, name, action)
                    .await
                    .unwrap()
            };
            for (name, action, expected) in [
                ("tool-call", "status", "도구 카드: detail"),
                ("thinking", "status", "생각 줄: 켬"),
                ("thinking", "off", "생각 줄: 끔"),
                ("thinking", "status", "생각 줄: 끔 · 근거: 채널 설정"),
                ("tool-call", "status", "도구 카드: detail"),
                ("thinking", "on", "생각 줄: 켬"),
            ] {
                let reply = call(name, action).await;
                assert!(reply.contains(expected), "{reply}");
            }
            for (action, level) in [
                ("off", Level::Off),
                ("minimal", Level::Minimal),
                ("detail", Level::Detail),
            ] {
                let change = call("tool-call", action).await;
                assert!(change.contains(action) && change.contains("진행 중인 묶음"));
                let stored = Display::Tool.status(root.path(), channel).unwrap().unwrap();
                assert_eq!((stored.enabled, stored.by), (level, 42));
                let status = call("tool-call", "status").await;
                assert!(status.contains(&format!("도구 카드: {action} · 근거: 채널 설정")));
                assert!(status.contains(data.provider.display_name()));
                assert!(status.contains("<@42>"));
            }
        }
    }
}

#[tokio::test]
async fn auth_rejection_has_no_reply_or_files() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let _boot = test_override::force_channels(&[(101, ClaudeTui)]);
    let transport = ActionTransport::new(discord_mock::DiscordMockState::new()).await;
    let data = Data {
        shared: crate::services::discord::make_shared_data_for_tests(),
        token: String::new(),
        provider: ProviderKind::Claude,
    };
    for name in ["tool-call", "thinking"] {
        for action in ["off", "status"] {
            data.shared.settings.write().await.owner_user_id = None;
            assert!(invoke(&transport, &data, 101, name, action).await.is_none());
            data.shared.settings.write().await.owner_user_id = Some(42);
            let reply = invoke(&transport, &data, 102, name, action).await.unwrap();
            assert!(reply.contains("O 출력 채널이 아니라"));
        }
    }
    assert!(!root.path().join("o_tool_card_switch").exists());
}
