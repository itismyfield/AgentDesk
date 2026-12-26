use super::*;
use serde_json::json;

#[test]
fn status_all_orders_both_nodes_and_drops_offline_evidence() {
    let local = json!({"1":["done", 10], "2":["working", null], "4":["idle", 30]});
    let mut node = json!({"instance_id":"mini","status":"online",
        "capabilities":{"channel_presence":{"3":["blocked", 40]}}});
    let sessions = ["1", "2", "3", "4", "5"].map(|id| {
        (
            id,
            (
                Some("2026-12-26 09:00:00"),
                Some(if matches!(id, "3" | "5") {
                    "mini"
                } else {
                    "book"
                }),
            ),
        )
    });
    let report = |node| render(HashMap::from(sessions), &[node], &local, Some("book"));
    assert_eq!(
        report(node.clone()),
        "<#3> 답 기다림 <t:40:R>\n<#2> 작업 중\n<#1> 끝남 <t:10:R>\n쉬는 채널 1개, 확인 안 된 채널 1개"
    );
    node["status"] = json!("offline");
    let text = report(node);
    assert!(text.contains("다른 컴퓨터의 상태를 읽지 못했습니다."));
    assert!(text.contains("<#2>") && !text.contains("<#3>"));
}

#[test]
fn status_all_keeps_waiting_first_in_one_discord_message() {
    let ids: Vec<_> = (1..=150)
        .map(|i| (1_500_000_000_000_000_000u64 + i).to_string())
        .collect();
    let mut local = json!({});
    for id in &ids {
        local[id.as_str()] = json!(["done", 1790000000]);
    }
    local[ids[149].as_str()] = json!(["blocked", 1790000000]);
    let sessions = ids.iter().map(|id| (id.as_str(), (None, None))).collect();
    let text = render(sessions, &[], &local, None);
    assert!(text.starts_with(&format!("<#{}> 답 기다림", ids[149])));
    assert!(text.encode_utf16().count() <= 2000);
    assert!(text.contains(&format!("외 {}개", 150 - text.matches("<#").count())));
}

#[cfg(unix)]
use crate::services::discord::admin_host_guard::tests::Recorder;

#[cfg(unix)]
async fn bot_seeing(channels: Value, threads: Value) -> Recorder {
    Recorder::start_with(std::sync::Arc::new(move |_,path| Some(match path {
        "/api/v10/guilds/42" => json!({"id":"42","name":"team","owner_id":"1",
            "verification_level":0,"default_message_notifications":0,"explicit_content_filter":0,
            "roles":[{"id":"42","name":"@everyone","permissions":"1024","color":0,"colors":{"primary_color":0},
                "hoist":false,"position":0,"managed":false,"mentionable":false}],
            "emojis":[],"features":[],"mfa_level":0,"system_channel_flags":0,"premium_tier":0,
            "preferred_locale":"ko","nsfw_level":0,"stickers":[],"premium_progress_bar_enabled":false}),
        "/api/v10/guilds/42/members/7" => json!({"user":{"id":"7","username":"member","discriminator":"0001"},"roles":[],"deaf":false,"mute":false,"flags":0}),
        "/api/v10/guilds/42/channels" => channels.clone(),
        "/api/v10/guilds/42/threads/active" => json!({"threads":threads,"members":[]}),
        "/api/v10/channels/23/thread-members/7" => json!({"id":"23","user_id":"7","join_timestamp":"2026-12-26T00:00:00Z","flags":0}),
        _ => return None,
    }))).await
}

#[cfg(unix)]
#[tokio::test]
async fn status_all_requires_parent_visibility_and_private_membership() {
    let api = bot_seeing(json!([
        {"id":"10","name":"public","guild_id":"42","type":0},
        {"id":"11","name":"hidden","guild_id":"42","type":0,"permission_overwrites":[{"type":1,"id":"7","allow":"0","deny":"1024"}]}]),
        json!([
        {"id":"20","name":"open","guild_id":"42","type":11,"parent_id":"10"},
        {"id":"21","name":"hidden","guild_id":"42","type":11,"parent_id":"11"},
        {"id":"22","name":"private","guild_id":"42","type":12,"parent_id":"10"},
        {"id":"23","name":"joined","guild_id":"42","type":12,"parent_id":"10"}])).await;
    let visible = visible_channels(&[&api.http], GuildId::new(42), UserId::new(7))
        .await
        .unwrap();
    assert!(visible.contains_key("10") && visible.contains_key("20"));
    assert!(visible.contains_key("23"));
    assert_eq!(visible.len(), 3);
}

#[cfg(unix)]
#[tokio::test]
async fn status_all_lists_channels_only_another_bot_can_see() {
    let answering = bot_seeing(
        json!([{"id":"10","name":"codex","guild_id":"42","type":0}]),
        json!([]),
    )
    .await;
    let other = bot_seeing(
        json!([{"id":"30","name":"claude","guild_id":"42","type":0}]),
        json!([{"id":"31","name":"working","guild_id":"42","type":11,"parent_id":"30"}]),
    )
    .await;
    let bots: [&Http; 2] = [&answering.http, &other.http];
    let visible = visible_channels(&bots, GuildId::new(42), UserId::new(7))
        .await
        .unwrap();
    assert!(
        ["10", "30", "31"]
            .iter()
            .all(|id| visible.contains_key(*id))
    );
}
