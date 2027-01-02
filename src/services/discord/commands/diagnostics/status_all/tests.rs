use super::*;
use serde_json::json;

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
    let (text, full) = render(sessions, &[], Some(&local));
    assert_eq!(full.unwrap().matches("<#").count(), 150);
    assert!(
        text.lines()
            .nth(1)
            .unwrap()
            .starts_with(&format!("<#{}> 답변 대기", ids[149]))
    );
    assert!(text.encode_utf16().count() <= 2000);
    assert!(text.contains(&format!("외 {}개", 150 - text.matches("<#").count())));
}

#[cfg(unix)]
use crate::services::chat::discord_fixture::make_shared_data_for_tests;
#[cfg(unix)]
use crate::services::chat::state::test_rest;
#[cfg(unix)]
use crate::services::{
    chat::{host_defer_gate::tests::postgres, test_fixtures::recorder::Recorder},
    cluster::node_registry::register_boot_for_tests,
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
    use crate::services::dispatched_sessions::{HookSessionBody, hook_session_with_query};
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
    let state = adk_engine::app_state::AppState::<()> {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config.clone()),
        broadcast_tx: adk_runtime::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: None,
        cluster_instance_id: config.cluster.instance_id.clone(),
    };
    for body in sessions {
        let mut body: HookSessionBody = serde_json::from_value(body).unwrap();
        let provider = body.provider.as_deref().unwrap();
        let hash = crate::utils::discord::discord_token_hash(provider);
        body.session_key = format!("{provider}/{hash}/{id}:{}", body.session_key);
        body.identity_kind = Some("discord_channel".into());
        body.discord_token_hash = Some(hash);
        hook_session_with_query(State(state.clone()), Query(Default::default()), Json(body))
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
    let registry = crate::services::chat::outbound::registry::new_registry();
    registry
        .register_standby("codex".into(), make_shared_data_for_tests())
        .await;
    let bots = registry.unbound_runtime_snapshot().await;
    for_member(pool, bots, GuildId::new(42), UserId::new(7), caller)
        .await
        .unwrap()
        .0
}

#[cfg(unix)]
#[tokio::test]
async fn crash_without_a_recoverable_turn_leaves_the_session_and_peer_idle_pg() {
    use crate::domain::{ids::ChannelId, provider::ProviderKind};
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::input::boot_native::prepare_native_boot;
    use crate::services::chat::{actions::build_status_report, mailbox_try_start_turn};
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let (db, pool) = postgres().await;
    let provider = ProviderKind::Antigravity;
    let channel = ChannelId::new(12520001);
    let runtime = || {
        let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let data = Arc::get_mut(&mut shared).unwrap();
        data.provider = provider.clone();
        data.token_hash = crate::utils::discord::discord_token_hash(provider.as_str());
        shared
    };
    let peer = runtime();
    let original = runtime();
    let turn = Arc::new(crate::services::provider::CancelToken::new());
    assert!(mailbox_try_start_turn(&original, channel, turn.clone(), 7.into(), 20.into()).await);
    node(
        &pool,
        "runner",
        json!({}),
        [json!({
            "session_key":"parent", "channel_id":channel.to_string(), "provider":provider.as_str(),
            "status":"turn_active", "turn_start_nonce":turn.turn_nonce()
        })],
    )
    .await;
    drop(turn);
    drop(original);
    let report = async || build_status_report(&peer, &provider, channel).await.0.state;
    assert!(report().await.contains("작업 진행 중"));
    node(&pool, "runner", json!({}), []).await;
    {
        let _hosts = crate::config::session_hosts::force_for_test(Some("runner"), &[]);
        let restarted = runtime();
        let owner =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(root.path()).unwrap();
        assert!(restarted.restart.replay_restart.set(owner).is_ok());
        restarted
            .restart
            .reconcile_done
            .store(false, std::sync::atomic::Ordering::Release);
        assert!(prepare_native_boot(&restarted, &provider).await);
    }
    let key = format!("antigravity/{}/runner:parent", peer.token_hash);
    let row = crate::db::dispatched_sessions::load_session_event_payload_pg(&pool, &key)
        .await
        .unwrap()
        .unwrap();
    let status = report().await;
    assert!(
        row["status"] == "idle" && status.contains("쉬는 중"),
        "{} {status}",
        row["status"]
    );
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn status_all_lists_remote_work_before_the_first_presence_sample_pg() {
    let (db, pool) = postgres().await;
    let thread = 10u64.pow(15).to_string();
    let a = node(&pool, "a", json!({"10":["blocked",40], (thread.as_str()):["done",10]}), [
        json!({"session_key":"waiting","channel_id":"10","provider":"claude","status":"working"}),
        json!({"session_key":"finished","channel_id":thread,"parent_channel_id":"10","thread_channel_id":thread,"provider":"claude","status":"idle"}),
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
        let mut lines = text.lines().filter(|line| line.starts_with("<#"));
        assert_eq!(lines.next(), Some("<#10> 답변 대기 <t:40:R>"));
        assert_eq!(lines.next(), Some("<#20> 작업 진행 중"));
        assert_eq!(
            lines.next(),
            Some(format!("<#{thread}> 끝남 <t:10:R>").as_str())
        );
        assert!(lines.next().is_none());
        assert!(text.contains("쉬는 채널 0개") && text.contains("확인 안 된 채널 0개"));
    }
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn status_all_on_an_empty_node_lists_remote_parent_and_thread_pg() {
    let (db, pool) = postgres().await;
    let thread = 10u64.pow(15).to_string();
    let caller = node(&pool, "a", json!({}), []).await;
    node(&pool, "b", json!({"20":["done",10], (thread.as_str()):["unknown",70]}), [
        json!({"session_key":"waiting","channel_id":"10","provider":"codex","status":"awaiting_user"}),
        json!({"session_key":"busy","channel_id":thread,"parent_channel_id":"10","thread_channel_id":thread,"provider":"codex","status":"working"}),
        json!({"session_key":"done","channel_id":"20","provider":"antigravity","status":"idle"}),
    ]).await;
    let text = report_from(&pool, &caller, &thread).await;
    let mut lines = text.lines().filter(|line| line.starts_with("<#"));
    assert_eq!(lines.next(), Some("<#10> 답변 대기"));
    assert_eq!(
        lines.next(),
        Some(format!("<#{thread}> 작업 진행 중").as_str())
    );
    assert_eq!(lines.next(), Some("<#20> 끝남 <t:10:R>"));
    assert!(lines.next().is_none());
    assert!(text.contains("쉬는 채널 0개") && text.contains("확인 안 된 채널 0개"));
    db.drop().await;
}
