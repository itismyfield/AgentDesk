use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::tui_o::{cutover::test_override, store::fault};

#[test]
fn published_sync_failure_response_and_status_match_the_live_value() {
    isolated(async {
        let root = crate::config::runtime_root().unwrap();
        let _boot = test_override::force_channels(&[(discord_mock::CHANNEL_ID, ClaudeTui)]);
        crate::config_live_reload::install(
            serde_json::from_value(json!({
                "server": {}, "tui_o": {"tool_cards": {"enabled": false}}
            }))
            .unwrap(),
        );
        let rig = Rig::new().await;
        let data = data(ProviderKind::Claude);
        data.shared.settings.write().await.owner_user_id = Some(42);
        let failure = fault::plant(
            &root,
            fault::Step::ReplaceDirSync,
            std::io::ErrorKind::Other,
            Some(1),
        );
        let change = rig
            .invoke_inner(&data, "tool-call", Some(("action", "detail")), false)
            .await;
        drop(failure);
        let reply = change["replies"][0]["data"]["content"].as_str().unwrap();
        assert!(reply.contains("현재 설정은 적용됐지만"));
        assert!(reply.contains("실효값은 끔"));
        let status = rig
            .invoke_inner(&data, "tool-call", Some(("action", "status")), false)
            .await;
        let reply = status["replies"][1]["data"]["content"].as_str().unwrap();
        assert!(reply.contains("도구 카드: off · 근거: 설정 전체 차단"));
        assert!(reply.contains("<@42>"));
        let thinking = rig
            .invoke_inner(&data, "thinking", Some(("action", "status")), false)
            .await;
        let reply = thinking["replies"][2]["data"]["content"].as_str().unwrap();
        assert!(reply.starts_with("생각 줄: 켬 · 근거: 기본값"));
    });
}
