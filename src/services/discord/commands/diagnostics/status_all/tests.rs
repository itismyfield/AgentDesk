use super::*;
use serde_json::json;

#[test]
fn status_all_orders_both_nodes_and_drops_offline_evidence() {
    let first = json!({"instance_id":"a","status":"online",
        "capabilities":{"channel_presence":{"1":["done", 10], "2":["working", null], "4":["idle", 30]}}});
    let mut node = json!({"instance_id":"b","status":"online",
        "capabilities":{"channel_presence":{"3":["blocked", 40]}}});
    let sessions = ["1", "2", "3", "4", "5"].map(|id| {
        let owner = if matches!(id, "3" | "5") { "b" } else { "a" };
        let status = if id == "3" { "turn_active" } else { "idle" };
        (id, (None, Some(owner), status))
    });
    let report = |node| render(HashMap::from(sessions), &[first.clone(), node], None);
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
    let sessions = ids
        .iter()
        .map(|id| (id.as_str(), (None, None, "idle")))
        .collect();
    let text = render(sessions, &[], Some(&local));
    assert!(text.starts_with(&format!("<#{}> 답 기다림", ids[149])));
    assert!(text.encode_utf16().count() <= 2000);
    assert!(text.contains(&format!("외 {}개", 150 - text.matches("<#").count())));
}

#[cfg(unix)]
use crate::services::{
    cluster::node_registry::register_boot_for_tests,
    discord::{
        admin_host_guard::tests::Recorder, health::HealthRegistry,
        host_defer_gate::tests::postgres, make_shared_data_for_tests, shared_state::test_rest,
    },
};

#[cfg(unix)]
async fn bot_seeing(channels: Value, threads: Value) -> Recorder {
    Recorder::start_with(Arc::new(move |_,path| Some(match path {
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
    let visible = visible_channels([api.http.clone()], GuildId::new(42), UserId::new(7))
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
    let outside = Recorder::start_with_status(Arc::new(|_, _| {
        Some((
            axum::http::StatusCode::FORBIDDEN,
            json!({"code":50001,"message":"Missing Access"}),
        ))
    }))
    .await;
    let bots = [
        answering.http.clone(),
        outside.http.clone(),
        other.http.clone(),
    ];
    let visible = visible_channels(bots, GuildId::new(42), UserId::new(7))
        .await
        .unwrap();
    assert!(
        ["10", "30", "31"]
            .iter()
            .all(|id| visible.contains_key(*id))
    );
}

#[cfg(unix)]
async fn node<const N: usize>(
    pool: &sqlx::PgPool,
    id: &str,
    presence: Value,
    sessions: [Value; N],
) -> crate::config::ClusterConfig {
    use crate::services::dispatched_sessions::hook_session_with_query;
    use axum::{
        Json,
        extract::{Query, State},
    };
    let mut config = crate::config::Config::default();
    let cluster = &mut config.cluster;
    cluster.enabled = true;
    cluster.instance_id = Some(id.into());
    cluster
        .capabilities
        .insert("channel_presence".into(), presence);
    register_boot_for_tests(pool, &config, config.cluster.role)
        .await
        .unwrap();
    let state = crate::app_state::AppState::<()> {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config.clone()),
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: config.cluster.instance_id.clone(),
    };
    for body in sessions {
        let body = Json(serde_json::from_value(body).unwrap());
        hook_session_with_query(State(state.clone()), Query(Default::default()), body)
            .await
            .unwrap();
    }
    config.cluster
}

#[cfg(unix)]
async fn report_from(
    pool: &sqlx::PgPool,
    caller: &crate::config::ClusterConfig,
    thread: &str,
) -> String {
    let api = bot_seeing(
        json!([
        {"id":"10","name":"parent","guild_id":"42","type":0},
        {"id":"20","name":"other","guild_id":"42","type":0}]),
        json!([{"id":thread,"name":"child","guild_id":"42","type":11,"parent_id":"10"}]),
    )
    .await;
    let _rest = test_rest::install(api.http.clone());
    let registry = HealthRegistry::new();
    registry
        .register_standby("codex".into(), make_shared_data_for_tests())
        .await;
    let bots = registry.unbound_runtime_snapshot().await;
    for_member(pool, bots, GuildId::new(42), UserId::new(7), caller)
        .await
        .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn status_all_lists_remote_work_before_the_first_presence_sample_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = postgres().await;
    let thread = 10u64.pow(15).to_string();
    let a = node(&pool, "a", json!({"10":["blocked",40], (thread.as_str()):["done",10]}), [
        json!({"session_key":"waiting","channel_id":"10","provider":"claude","status":"working"}),
        json!({"session_key":"finished","channel_id":"10","thread_channel_id":thread,"provider":"claude","status":"idle"}),
    ]).await;
    let b = node(
        &pool,
        "b",
        json!({}),
        [json!({"session_key":"busy","channel_id":"20","provider":"codex","status":"working"})],
    )
    .await;
    for caller in [a, b] {
        let text = report_from(&pool, &caller, &thread).await;
        assert_eq!(
            text,
            format!(
                "<#10> 답 기다림 <t:40:R>\n<#20> 작업 중\n<#{thread}> 끝남 <t:10:R>\n쉬는 채널 0개, 확인 안 된 채널 0개"
            )
        );
    }
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn status_all_on_an_empty_node_lists_remote_parent_and_thread_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = postgres().await;
    let thread = 10u64.pow(15).to_string();
    let caller = node(&pool, "a", json!({}), []).await;
    node(&pool, "b", json!({"20":["done",10], (thread.as_str()):["unknown",70]}), [
        json!({"session_key":"waiting","channel_id":"10","provider":"codex","status":"awaiting_user"}),
        json!({"session_key":"busy","channel_id":"10","thread_channel_id":thread,"provider":"codex","status":"working"}),
        json!({"session_key":"done","channel_id":"20","provider":"antigravity","status":"idle"}),
    ]).await;
    let text = report_from(&pool, &caller, &thread).await;
    assert_eq!(
        text,
        format!(
            "<#10> 답 기다림\n<#{thread}> 작업 중\n<#20> 끝남 <t:10:R>\n쉬는 채널 0개, 확인 안 된 채널 0개"
        )
    );
    db.drop().await;
}
