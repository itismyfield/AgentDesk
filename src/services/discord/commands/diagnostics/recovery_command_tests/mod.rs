use super::*;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
#[cfg(unix)]
use crate::receive::handle_command_panel;

mod node;
mod restart;
mod status;

const SESSION_ID: &str = "세션 번호(session_id)";
const CWD: &str = "작업 폴더(cwd)";

fn detail<'a>(report: &'a str, field: &str) -> &'a str {
    let label = format!("- {field}: ");
    report
        .lines()
        .find_map(|line| line.strip_prefix(&label))
        .unwrap_or_else(|| panic!("missing {field} in {report}"))
}

#[cfg(unix)]
async fn deferred_report(
    api: &crate::services::chat::test_fixtures::recorder::Recorder,
    data: &crate::services::chat::Data,
    channel: ChannelId,
    name: &str,
) -> String {
    use crate::commands::cancel_backstop_tests::invoke_real_slash_action_with_options;
    use crate::domain::ids::UserId;
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    use serde_json::{Value, json};

    let (_, gateway_url, gateway) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let ctx =
        discord_mock::serenity_context(format!("http://127.0.0.1:{}", api.port), gateway_url).await;
    let command = match name {
        "node" => super::super::node::cmd_node(),
        _ => cmd_status(),
    };
    assert!(
        invoke_real_slash_action_with_options(
            &ctx,
            data,
            channel,
            UserId::new(1),
            command,
            name,
            json!([]),
        )
        .await
    );
    let calls = api.take();
    let mut responses = calls
        .iter()
        .filter(|call| call.contains("/callback ") || call.contains("/webhooks/"));
    let ack = responses.next().expect("interaction callback");
    let (_, body) = ack.split_once("/callback ").expect("initial response");
    assert_eq!(
        serde_json::from_str::<Value>(body).unwrap()["type"],
        5,
        "{calls:?}"
    );
    if name == "status" {
        let ack: Value = serde_json::from_str(body).unwrap();
        assert_eq!(ack["data"]["flags"].as_u64().unwrap_or_default() & 64, 0);
    }
    let followup = responses.next_back().expect("report response");
    assert!(followup.contains("/webhooks/"), "{calls:?}");
    let body = followup.splitn(3, ' ').nth(2).unwrap();
    if name == "status" {
        let card: Value = serde_json::from_str(body).unwrap();
        let parts = card["components"][0]["components"].as_array().unwrap();
        let fold = parts.iter().find(|part| part["type"] == 24).unwrap();
        assert_eq!(fold["items"][0]["expanded"], false);
        let front = parts[0]["content"].as_str().unwrap();
        assert!(front.contains("**쉬는 중**\n실행 컴퓨터 없음\n"), "{front}");
        let body = fold["items"][0]["components"][0]["content"]
            .as_str()
            .unwrap();
        assert!(!body.contains("실행 컴퓨터"));
        for field in ["AI ", "작업 폴더"] {
            assert!(body.contains(field) && !front.contains(field));
        }
        let button = &parts.iter().find(|part| part["type"] == 1).unwrap()["components"][0];
        for (user, id) in [(2, 900001), (1, 900002), (1, 900001)] {
            let mut message = discord_mock::user_message(id, "");
            message.channel_id = ids::sdk_channel(channel);
            let mut actor = message.author.clone();
            actor.id = poise::serenity_prelude::UserId::new(user);
            let click = serde_json::from_value(json!({
                "id":"940487400000042","application_id":"940487400000003",
                "data":{"custom_id":button["custom_id"],"component_type":2},
                "guild_id":message.guild_id, "channel_id":channel.to_string(),
                "token":"test-token","version":1,"message":message,"locale":"ko",
                "entitlements":[],"attachment_size_limit":10485760,"user":actor
            }))
            .unwrap();
            handle_command_panel(&ctx, &click, data, "status")
                .await
                .unwrap();
            let calls = api.take();
            let payload = calls
                .iter()
                .find_map(|c| c.split_once("/callback "))
                .unwrap()
                .1;
            let answer: Value = serde_json::from_str(payload).unwrap();
            let private = &answer["data"];
            assert_ne!(private["flags"].as_u64().unwrap() & 64, 0);
            let text = private["content"].as_str().unwrap();
            if user != 1 || id != 900001 {
                for private in ["namespace", "session_id", "cwd"] {
                    assert!(!text.contains(private), "{text}");
                }
            } else {
                for field in [CWD, SESSION_ID] {
                    assert!(!detail(text, field).is_empty(), "{text}");
                }
                for field in [
                    "provider:",
                    "실행 노드:",
                    "namespace:",
                    "state:",
                    "transcript:",
                    "raw_provider_session_id:",
                    "session_key:",
                    "pane:",
                    "owner:",
                    "interventions",
                    "uploads",
                    "items",
                    "cleared",
                ] {
                    assert!(text.contains(field), "{field}: {text}");
                }
            }
        }
    }
    gateway.abort();
    body.to_owned()
}
