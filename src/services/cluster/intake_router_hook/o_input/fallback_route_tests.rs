use crate::config::runtime_profile::InputFallbackScope;
use crate::services::cluster::intake_router_hook::owner_record::{
    OwnerIdentity, cleanup, snapshot::tests::Fixture,
};
use crate::services::cluster::intake_router_hook::pg_tests::ctx_for_channel;
use crate::services::cluster::intake_router_hook::*;

struct Config {
    _guards: [crate::config::TestEnvVarGuard; 2],
    _live: crate::config_live_reload::TestLiveGuard,
    _root: tempfile::TempDir,
}
fn install(edit: impl FnOnce(&mut crate::config::ClusterIntakeRoutingConfig)) -> Config {
    let live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.yaml");
    std::fs::write(&path, "server: {}\n").unwrap();
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let guards = [
        set("AGENTDESK_ROOT_DIR", root.path()),
        set("AGENTDESK_CONFIG", &path),
    ];
    reinstall(edit);
    Config {
        _guards: guards,
        _live: live,
        _root: root,
    }
}
fn reinstall(edit: impl FnOnce(&mut crate::config::ClusterIntakeRoutingConfig)) {
    let mut config = crate::config::Config::default();
    config.cluster.intake_routing.enabled = true;
    config.cluster.intake_routing.mode = crate::config::ClusterIntakeRoutingMode::Enforce;
    edit(&mut config.cluster.intake_routing);
    crate::config_live_reload::install(config);
}
fn active(channel: &str) -> impl FnOnce(&mut crate::config::ClusterIntakeRoutingConfig) {
    let channel = channel.to_owned();
    move |routing| {
        routing.input_fallback_enabled = true;
        routing.input_fallback_scope = InputFallbackScope::Pilot;
        routing.input_fallback_pilot_channel_ids = vec![channel];
        routing.input_fallback_pair_instance_ids = vec!["mac-a".into(), "mac-b".into()];
    }
}

async fn offline(f: &Fixture, instance: &str) {
    sqlx::query("UPDATE worker_nodes SET last_heartbeat_at=NOW()-INTERVAL '10 minutes' WHERE instance_id=$1")
        .bind(instance).execute(&f.pool).await.unwrap();
}
async fn forwarded(f: &Fixture, ctx: &IntakeRouterContext<'_>) -> i64 {
    match try_route_intake(&f.pool, ctx).await {
        IntakeRouterDecision::Forwarded { outbox_id, .. } => outbox_id,
        other => panic!("{other:?}"),
    }
}
async fn notices(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM message_outbox WHERE source='routing_transition'")
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn row(f: &Fixture, id: i64) -> (String, String, Option<i64>) {
    sqlx::query_as(
        "SELECT routing_state,target_instance_id,owner_generation FROM intake_outbox WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&f.pool)
    .await
    .unwrap()
}
async fn done(f: &Fixture, id: i64) {
    sqlx::query("UPDATE intake_outbox SET status='done' WHERE id=$1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
}
async fn open_route(f: &Fixture, channel: &str, message: &str) -> i64 {
    crate::db::intake_outbox::insert_pending(
        &f.pool,
        &owner_record::output::tests::payload(channel, message, "mac-b"),
        1,
        None,
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_fallback_queued_followers_resume_in_order_without_new_input_pg() {
    const CHANNEL: &str = "73369408";
    let _config = install(active(CHANNEL));
    let f = Fixture::new(CHANNEL).await;
    offline(&f, "mac-a").await;
    let open = open_route(&f, CHANNEL, "7336940801").await;
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, CHANNEL);
    ctx.leader_instance_id = "mac-b";
    let first = forwarded(&f, &ctx).await;
    let bundle = f.bundle_ref(CHANNEL, "10001").await;
    let refs = [bundle.clone()];
    let sources = vec!["10000".to_string(), "10001".to_string()];
    ctx.user_msg_id = "10001";
    ctx.user_text = "queued follower";
    ctx.reply_context = Some("follower reply");
    ctx.replay_source_message_ids = Some(&sources);
    ctx.attachment_refs = &refs;
    let second = forwarded(&f, &ctx).await;
    let planned: Vec<(i64, Option<String>)> = sqlx::query_as("SELECT id,routing_plan->>'target' FROM intake_outbox WHERE routing_state='held' ORDER BY id")
        .fetch_all(&f.pool).await.unwrap();
    assert_eq!(
        planned,
        vec![
            (first, Some("mac-b".into())),
            (second, Some("mac-b".into()))
        ],
        "every held input carries its own plan"
    );
    done(&f, open).await;
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    assert_eq!(row(&f, first).await.0, "admitted");
    assert_eq!(
        row(&f, second).await.0,
        "held",
        "the follower waits its turn"
    );
    done(&f, first).await;
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    let follower: (String, String, Option<String>, Option<Vec<String>>, serde_json::Value) = sqlx::query_as("SELECT routing_state,target_instance_id,reply_context,replay_source_message_ids,attachment_refs FROM intake_outbox WHERE id=$1")
        .bind(second).fetch_one(&f.pool).await.unwrap();
    assert_eq!(
        (follower.0.as_str(), follower.1.as_str()),
        ("admitted", "mac-b"),
        "a queued follower resumes without another user input"
    );
    assert_eq!(follower.2.as_deref(), Some("follower reply"));
    assert_eq!(follower.3, Some(sources.clone()));
    assert_eq!(follower.4, serde_json::json!([bundle]));
    assert_eq!(notices(&f).await, 1);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn held_input_resumes_when_an_equal_revision_choice_replaces_its_inherited_node_pg() {
    const CHANNEL: &str = "73369414";
    let _config = install(active(CHANNEL));
    let f = Fixture::new(CHANNEL).await;
    offline(&f, "mac-a").await;
    let open = open_route(&f, CHANNEL, "7336941401").await;
    let pick = async |provider| {
        sqlx::query("INSERT INTO channel_home_preferences(provider,raw_channel_id,mode,home_instance_id,revision,operation_id) VALUES($1,$2,'override','mac-a',1,gen_random_uuid())")
            .bind(provider).bind(CHANNEL).execute(&f.pool).await.unwrap();
    };
    pick("antigravity").await;
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, CHANNEL);
    ctx.leader_instance_id = "mac-b";
    let held = forwarded(&f, &ctx).await;
    assert_eq!(row(&f, held).await.0, "held");
    pick("codex").await;
    done(&f, open).await;
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    let (state, target, _) = row(&f, held).await;
    assert_eq!((state.as_str(), target.as_str()), ("admitted", "mac-b"));
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_fallback_plan_failure_rolls_back_custody_and_retry_admits_once_pg() {
    const CHANNEL: &str = "73369409";
    let _config = install(active(CHANNEL));
    let f = Fixture::new(CHANNEL).await;
    offline(&f, "mac-a").await;
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, CHANNEL);
    ctx.leader_instance_id = "mac-b";
    sqlx::query(
        "ALTER TABLE intake_outbox ADD CONSTRAINT reject_plan CHECK (routing_plan IS NULL)",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let decision = try_route_intake(&f.pool, &ctx).await;
    assert!(
        matches!(
            &decision,
            IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::RoutingDependencyFailed { detail }
            } if detail.contains("reject_plan")
        ),
        "{decision:?}"
    );
    sqlx::query("ALTER TABLE intake_outbox DROP CONSTRAINT reject_plan")
        .execute(&f.pool)
        .await
        .unwrap();
    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM intake_outbox WHERE channel_id=$1")
            .bind(CHANNEL)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        remaining, 0,
        "failed plan left a receipt or delivery behind"
    );

    let retried = forwarded(&f, &ctx).await;
    let deliveries: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT id,routing_state,target_instance_id FROM intake_outbox WHERE channel_id=$1 AND NOT replay_only",
    )
    .bind(CHANNEL)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        deliveries,
        vec![(retried, "admitted".into(), "mac-b".into())]
    );
    f.finish().await;
}

async fn expire_cleanup(f: &Fixture, generation: i64) {
    sqlx::query("UPDATE intake_session_owners SET routing_cleanup_deadline=NOW()-INTERVAL '1 second' WHERE generation=$1")
        .bind(generation).execute(&f.pool).await.unwrap();
}
async fn acquire(f: &Fixture, id: &OwnerIdentity, instance: &str) {
    let mut tx = f.pool.begin().await.unwrap();
    owner_record::custody::lock(&mut tx, id).await.unwrap();
    owner_record::acquire_owner_in_tx(&mut tx, id, instance)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_fallback_switch_resumes_retired_pending_and_announces_once_pg() {
    for (channel, placed) in [("73369412", true), ("73369413", false)] {
        let _config = install(active(channel));
        let f = Fixture::new(channel).await;
        let id = OwnerIdentity::new("claude", channel);
        let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, channel);
        ctx.leader_instance_id = "mac-a";
        let r0 = if placed {
            acquire(&f, &id, "mac-a").await;
            crate::db::intake_outbox::insert_pending(
                &f.pool,
                &owner_record::output::tests::payload(channel, "7336941201", "mac-a"),
                1,
                None,
            )
            .await
            .unwrap()
        } else {
            forwarded(&f, &ctx).await
        };
        let before: (String, Option<Vec<String>>) = sqlx::query_as(
            "SELECT user_text,replay_source_message_ids FROM intake_outbox WHERE id=$1",
        )
        .bind(r0)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        let base = notices(&f).await;
        offline(&f, "mac-a").await;
        ctx.leader_instance_id = "mac-b";
        ctx.user_msg_id = "10001";
        ctx.user_text = "switch input";
        let r1 = forwarded(&f, &ctx).await;
        expire_cleanup(&f, 0).await;
        cleanup::advance_pending(&f.pool, "claude").await.unwrap();
        assert_eq!(
            row(&f, r0).await,
            ("admitted".into(), "mac-b".into(), Some(1)),
            "{channel}: the retired input resumes first without another user input"
        );
        assert_eq!(row(&f, r1).await.0, "held");
        let after: (String, Option<Vec<String>>) = sqlx::query_as(
            "SELECT user_text,replay_source_message_ids FROM intake_outbox WHERE id=$1",
        )
        .bind(r0)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(
            after, before,
            "{channel}: body and sources survive retirement"
        );
        done(&f, r0).await;
        cleanup::advance_pending(&f.pool, "claude").await.unwrap();
        assert_eq!(
            row(&f, r1).await,
            ("admitted".into(), "mac-b".into(), Some(1))
        );
        assert_eq!(
            notices(&f).await - base,
            1,
            "{channel}: the move to mac-b is announced exactly once"
        );
        f.finish().await;
    }
}

fn home_boot(
    channel: &str,
    home: Option<&str>,
) -> crate::services::tui_o::cutover::test_override::ChannelsGuard {
    use crate::services::tui_o::{channel_policy::BootChannels, cutover};
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
        "agents":[{"id":"custody-agent","name":"fixture",
            "channels":{"claude":{"id":channel,"runtime":"tui","o_home":home}}}],
        "tui_o":{"writer":{"all_tui":true}}
    }))
    .unwrap();
    cutover::test_override::force_boot(BootChannels::validate(&config).unwrap())
}

fn home_input(channel: &str) -> IntakeRouterContext<'_> {
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Disabled, channel);
    ctx.leader_instance_id = "mac-a";
    ctx
}

use crate::services::session_host::thread_host::{self, Mode};
struct ParentMode(u64);
impl ParentMode {
    fn set(parent: u64, mode: Mode) -> Self {
        thread_host::saved_mode_for_test(parent, Some(mode));
        Self(parent)
    }
}
impl Drop for ParentMode {
    fn drop(&mut self) {
        thread_host::saved_mode_for_test(self.0, None);
    }
}

#[tokio::test]
async fn screen_input_requires_the_target_host_before_custody_pg() {
    const TARGET: &str = "mac-b";
    let _config = install(|_| {});
    let f = Fixture::new("8486031").await;
    let _boot = home_boot(&f.channel, Some(TARGET));
    let _core = crate::config::session_hosts::force_for_test(Some("mac-a"), &[(8486031, TARGET)]);
    let mode = ParentMode::set(8486031, Mode::Tui);
    sqlx::query("UPDATE worker_nodes SET capabilities=jsonb_set(capabilities,'{intake_worker,screen_channels}','{}'::jsonb) WHERE instance_id=$1")
        .bind(TARGET).execute(&f.pool).await.unwrap();
    let ctx = home_input(&f.channel);
    assert_eq!(
        try_route_intake(&f.pool, &ctx).await,
        IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::StreamRequired
        }
    );
    let claim =
        || crate::db::intake_outbox::claim_pending_for_target(&f.pool, TARGET, "claude", "worker");
    assert!(claim().await.unwrap().is_none());
    drop(mode);
    let _stream = ParentMode::set(8486031, Mode::Stream);
    let publish = async |claude: &str| {
        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "agents": [{"id":"worker-agent","name":"fixture","channels":{
                "claude":{"id":claude,"runtime":"tui"},
                "codex":{"id":"8486034","runtime":"tui"},
                "antigravity":{"id":"8486035","runtime":"tui"}}}],
            "tui_o":{"writer":{"all_tui":true}}
        }))
        .unwrap();
        let known = {
            use crate::services::cluster::intake_worker_capabilities as worker;
            use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override};
            let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
            worker::capabilities_with_runtime_state(&serde_json::Value::Null)["intake_worker"]
                ["known_channels"]
                .clone()
        };
        assert_eq!(
            known,
            serde_json::json!({claude:"claude","8486034":"codex","8486035":"antigravity"})
        );
        sqlx::query("UPDATE worker_nodes SET capabilities=jsonb_set(capabilities,'{intake_worker,known_channels}',$2) WHERE instance_id=$1")
            .bind(TARGET).bind(known).execute(&f.pool).await.unwrap();
    };
    publish("8486033").await;
    let thread = crate::domain::channel::ChannelInfo::thread_for_test(8486032, 8486031);
    assert!(crate::services::tui_o::cutover::record_thread_child(
        &thread
    ));
    let mut in_thread = home_input("8486032");
    in_thread.policy_channel_id = &f.channel;
    for input in [&ctx, &in_thread] {
        assert_eq!(
            try_route_intake(&f.pool, input).await,
            IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::ChannelUnknown {
                    target_instance_id: TARGET.into()
                }
            }
        );
    }
    assert!(claim().await.unwrap().is_none());
    publish("8486031").await;
    let threaded = forwarded(&f, &in_thread).await;
    assert_eq!(claim().await.unwrap().map(|input| input.id), Some(threaded));
    let pending = forwarded(&f, &ctx).await;
    assert_eq!(row(&f, pending).await.1, TARGET);
    assert_eq!(claim().await.unwrap().map(|input| input.id), Some(pending));
    f.finish().await;
}

#[tokio::test]
async fn inputs_right_after_an_ai_switch_reach_a_screen_host_listing_the_old_ai_pg() {
    const TARGET: &str = "mac-b";
    let _config = install(|_| {});
    let f = Fixture::new("8486037").await;
    let _boot = home_boot(&f.channel, Some(TARGET));
    let _core = crate::config::session_hosts::force_for_test(Some("mac-a"), &[(8486037, TARGET)]);
    let _mode = ParentMode::set(8486037, Mode::Tui);
    let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    sqlx::query("UPDATE worker_nodes SET capabilities=jsonb_set(capabilities,'{intake_worker,screen_channels}','{\"8486037\":[\"claude\"]}') WHERE instance_id=$1")
        .bind(TARGET).execute(&f.pool).await.unwrap();
    let mut ctx = home_input(&f.channel);
    ctx.provider = "codex";
    let first = forwarded(&f, &ctx).await;
    ctx.user_msg_id = "10001";
    let second = forwarded(&f, &ctx).await;
    for expected in [Some(first), Some(second), None] {
        let claimed =
            crate::db::intake_outbox::claim_pending_for_target(&f.pool, TARGET, "codex", "worker")
                .await
                .unwrap()
                .map(|input| input.id);
        assert_eq!(claimed, expected);
        if let Some(id) = claimed {
            accept_input(&f, id).await;
            cleanup::advance_pending(&f.pool, "codex").await.unwrap();
        }
    }
    f.finish().await;
}

#[tokio::test]
async fn switched_ai_input_reaches_a_computer_that_knows_the_channel_pg() {
    const TARGET: &str = "mac-b";
    let _config = install(|_| {});
    let f = Fixture::new("8486036").await;
    let _boot = home_boot(&f.channel, Some(TARGET));
    let _core = crate::config::session_hosts::force_for_test(Some("mac-a"), &[(8486036, TARGET)]);
    let _stream = ParentMode::set(8486036, Mode::Stream);
    sqlx::query("UPDATE worker_nodes SET capabilities=jsonb_set(capabilities,'{intake_worker,known_channels}','{\"8486036\":\"claude\"}') WHERE instance_id=$1")
        .bind(TARGET).execute(&f.pool).await.unwrap();
    let mut ctx = home_input(&f.channel);
    ctx.provider = "codex";
    assert_eq!(
        try_route_intake(&f.pool, &ctx).await,
        IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::ChannelUnknown {
                target_instance_id: TARGET.into()
            }
        }
    );
    let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    let delivered = forwarded(&f, &ctx).await;
    let (state, target, _) = row(&f, delivered).await;
    assert_eq!((state.as_str(), target.as_str()), ("admitted", TARGET));
    done(&f, delivered).await;
    sqlx::query("UPDATE worker_nodes SET capabilities=capabilities #- '{execution_readiness,providers,codex}' WHERE instance_id=$1")
        .bind(TARGET).execute(&f.pool).await.unwrap();
    ctx.user_msg_id = "10001";
    let waiting = forwarded(&f, &ctx).await;
    assert_eq!(row(&f, waiting).await.0, "held");
    let reasons: Vec<String> =
        sqlx::query_scalar("SELECT content FROM message_outbox WHERE target='channel:8486036'")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert!(
        reasons
            .iter()
            .any(|reason| reason.contains("이 AI를 실행할 준비가 되지 않아")),
        "{reasons:?}"
    );
    f.finish().await;
}

#[tokio::test]
async fn screen_first_input_and_routine_follow_agent_default_pg() {
    let _config = install(|_| {});
    let f = Fixture::new("8486028").await;
    let _boot = home_boot(&f.channel, None);
    let _core = crate::config::session_hosts::force_for_test(Some("mac-a"), &[(8486028, "mac-a")]);
    let _mode = ParentMode::set(8486028, Mode::Tui);
    sqlx::query("UPDATE agents SET default_execution_node_id='mac-b' WHERE id='custody-agent'")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        routine_execution_target(&f.pool, "claude", &f.channel, "mac-a", true)
            .await
            .unwrap()
            .as_deref(),
        Some("mac-b")
    );
    let mut ctx = home_input(&f.channel);
    ctx.mode = IntakeRoutingMode::Enforce;
    let pending = forwarded(&f, &ctx).await;
    assert_eq!(
        row(&f, pending).await,
        ("admitted".into(), "mac-b".into(), Some(0))
    );
    use crate::services::tui_o::{cutover, ownership::execution};
    let claimed =
        crate::db::intake_outbox::claim_pending_for_target(&f.pool, "mac-b", "claude", "worker")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(claimed.id, pending);
    let permit = execution::read_observation(&f.pool, "claude", 8486028, "mac-b").await;
    cutover::boot_snapshot()
        .unwrap()
        .install_execution_observation(8486028, permit);
    assert!(
        cutover::intake_route::routed_home_ready(
            "claude",
            8486028,
            &f.channel,
            8486028,
            "mac-b",
            Some(0)
        )
        .await
    );
    accept_input(&f, pending).await;
    sqlx::query("UPDATE agents SET default_execution_node_id='mac-a' WHERE id='custody-agent'")
        .execute(&f.pool)
        .await
        .unwrap();
    ctx.user_msg_id = "10001";
    let next = forwarded(&f, &ctx).await;
    assert_eq!(
        row(&f, next).await,
        ("admitted".into(), "mac-b".into(), Some(0))
    );
    f.finish().await;
}

#[tokio::test]
async fn person_message_follows_the_computer_that_took_the_routine_pg() {
    use crate::services::tui_o::{cutover, ownership::execution};
    let _config = install(|_| {});
    let f = Fixture::new("8486047").await;
    let _boot = home_boot(&f.channel, None);
    let _core = crate::config::session_hosts::force_for_test(Some("mac-a"), &[(8486047, "mac-a")]);
    let _mode = ParentMode::set(8486047, Mode::Tui);
    let mut tx = f.pool.begin().await.unwrap();
    let id = OwnerIdentity::new("claude", &f.channel);
    owner_record::acquire_owner_in_tx(&mut tx, &id, "mac-b")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let home = cutover::intake_route::site_executor("claude", 8486047);
    let seen =
        execution::read_observation_at(&f.pool, "claude", 8486047, "mac-a", home.as_deref()).await;
    assert!(seen.is_err());
    cutover::boot_snapshot()
        .unwrap()
        .observe_for("claude", 8486047, seen);
    let mut ctx = home_input(&f.channel);
    ctx.mode = IntakeRoutingMode::Enforce;
    let pending = forwarded(&f, &ctx).await;
    assert_eq!(row(&f, pending).await.1, "mac-b");
    f.finish().await;
}

#[tokio::test]
async fn official_thread_starts_on_agent_default_and_keeps_its_owner_pg() {
    use crate::db::intake_outbox as outbox;
    use crate::services::tui_o::{cutover, ownership::execution};
    let _config = install(|_| {});
    let f = Fixture::new("8486016").await;
    let _boot = home_boot(&f.channel, None);
    sqlx::query(r#"UPDATE worker_nodes SET capabilities=jsonb_set(jsonb_set(capabilities,
        '{execution_readiness,os}', '"windows"'),'{intake_worker,features}',
        capabilities#>'{intake_worker,features}' || '["direct_relay_v1"]'::jsonb) WHERE instance_id='mac-b'"#)
        .execute(&f.pool).await.unwrap();
    let thread = crate::domain::channel::ChannelInfo::thread_for_test(8486017, 8486016);
    assert!(cutover::record_thread_child(&thread));
    let mut ctx = home_input("8486017");
    ctx.mode = IntakeRoutingMode::Enforce;
    ctx.policy_channel_id = &f.channel;
    let default = async |target: &str| {
        sqlx::query("UPDATE agents SET default_execution_node_id=$1 WHERE id='custody-agent'")
            .bind(target)
            .execute(&f.pool)
            .await
            .unwrap();
    };
    default("mac-b").await;
    {
        let _core =
            crate::config::session_hosts::force_for_test(Some("mac-a"), &[(8486016, "mac-a")]);
        let _mode = ParentMode::set(8486016, Mode::Tui);
        assert!(
            routine_execution_target(&f.pool, "claude", &f.channel, "mac-a", true)
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            try_route_intake(&f.pool, &ctx).await,
            IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::StreamRequired
            }
        ));
    }
    let _mode = (!cfg!(windows)).then(|| ParentMode::set(8486016, Mode::Stream));
    assert_eq!(
        routine_execution_target(&f.pool, "claude", &f.channel, "mac-a", true)
            .await
            .unwrap()
            .as_deref(),
        Some("mac-b")
    );
    for message in ["10004", "10005", "10006", "10007"] {
        ctx.user_msg_id = message;
        if message == "10005" {
            default("mac-a").await;
        }
        if matches!(message, "10006" | "10007") {
            f.home(
                &OwnerIdentity::new("claude", &f.channel),
                (message == "10006").then_some("mac-a"),
            )
            .await;
        }
        let pending = forwarded(&f, &ctx).await;
        assert_eq!(
            row(&f, pending).await,
            ("admitted".into(), "mac-b".into(), Some(0))
        );
        let claimed = outbox::claim_pending_for_target(&f.pool, "mac-b", "claude", "worker")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, pending);
        let permit = execution::read_observation(&f.pool, "claude", 8486017, "mac-b").await;
        cutover::boot_snapshot()
            .unwrap()
            .install_execution_observation(8486017, permit);
        let ready = cutover::intake_route::routed_home_ready(
            "claude",
            8486017,
            &claimed.channel_id,
            8486016,
            "mac-b",
            claimed.owner_generation,
        )
        .await;
        let _node = crate::config::session_hosts::force_for_test(Some("mac-b"), &[]);
        thread_host::DIRECT_FOR_TEST.lock().unwrap().insert(8486017);
        let seat = thread_host::recorded_seat(8486017, 8486016, "claude");
        thread_host::DIRECT_FOR_TEST
            .lock()
            .unwrap()
            .remove(&8486017);
        assert!(
            ready && matches!(seat, Some(thread_host::RecordedSeat::Direct)),
            "worker refused the active thread on input {message}"
        );
        accept_input(&f, pending).await;
    }
    f.finish().await;
}

async fn accept_input(f: &Fixture, pending: i64) {
    use crate::db::intake_outbox as outbox;
    assert!(
        outbox::mark_accepted(&f.pool, pending, "worker")
            .await
            .unwrap()
    );
    assert!(
        outbox::mark_spawned(&f.pool, pending, "worker")
            .await
            .unwrap()
    );
    assert!(outbox::mark_done(&f.pool, pending, "worker").await.unwrap());
}

#[tokio::test]
async fn held_first_input_follows_a_cleared_offline_default_pg() {
    let _config = install(|_| {});
    let f = Fixture::new("8486018").await;
    let _boot = home_boot(&f.channel, None);
    let _mode = ParentMode::set(8486018, Mode::Stream);
    let mut ctx = home_input(&f.channel);
    ctx.mode = IntakeRoutingMode::Enforce;
    offline(&f, "mac-b").await;
    sqlx::query(r#"UPDATE agents SET default_execution_node_id='mac-b', execution_requirements='{"os":"windows"}' WHERE id='custody-agent'"#)
        .execute(&f.pool).await.unwrap();
    let pending = forwarded(&f, &ctx).await;
    assert_eq!(row(&f, pending).await.0, "held");
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM message_outbox WHERE source='lifecycle_notifier' AND reason_code='external.unavailable' AND target=$1")
        .bind(format!("channel:{}",f.channel)).fetch_one(&f.pool).await.unwrap(), 1);
    assert!(
        crate::services::tui_o::ownership::execution::read(&f.pool, "claude", 8486018, "mac-a")
            .await
            .unwrap()
            .is_none()
    );
    sqlx::query("UPDATE agents SET default_execution_node_id=NULL, execution_requirements='{}' WHERE id='custody-agent'")
        .execute(&f.pool).await.unwrap();
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    assert_eq!(
        row(&f, pending).await,
        ("admitted".into(), "mac-a".into(), Some(0))
    );
    let claimed =
        crate::db::intake_outbox::claim_pending_for_target(&f.pool, "mac-a", "claude", "worker")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(claimed.id, pending);
    assert_eq!(claimed.user_text, ctx.user_text);
    assert_eq!(claimed.execution_requirements, serde_json::json!({}));
    crate::services::cluster::execution_requirements::validate_worker(&claimed).unwrap();
    accept_input(&f, pending).await;
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    assert!(
        crate::db::intake_outbox::claim_pending_for_target(&f.pool, "mac-a", "claude", "worker")
            .await
            .unwrap()
            .is_none()
    );
    f.finish().await;
}

async fn finish_switch(f: &Fixture, pending: i64, old: &str, target: &str) {
    assert_eq!(row(f, pending).await.0, "held");
    let work = cleanup::due(&f.pool, "claude", old)
        .await
        .unwrap()
        .pop()
        .unwrap();
    if old == "mac-a" {
        let native = work.routing_cleanup.native.as_ref().unwrap();
        assert_eq!(native["owner"], "idle-8486011");
        assert_eq!(native["host"], "herdr_core");
    }
    assert_eq!(work.routing_cleanup.pending, pending);
    assert_eq!(work.routing_cleanup.target, target);
    let claim = cleanup::claim(&f.pool, &work).await.unwrap().unwrap();
    assert!(cleanup::begin_end(&f.pool, &claim).await.unwrap());
    assert!(
        cleanup::respond(&f.pool, &claim, cleanup::Response::Ended)
            .await
            .unwrap()
    );
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    assert_eq!(
        row(f, pending).await,
        ("admitted".into(), target.into(), Some(1))
    );
    let owners: Vec<(String,String)> = sqlx::query_as("SELECT owner_instance_id,status FROM intake_session_owners WHERE raw_channel_id=$1 ORDER BY generation")
        .bind(&f.channel).fetch_all(&f.pool).await.unwrap();
    assert_eq!(
        owners,
        vec![
            (old.into(), "superseded".into()),
            (target.into(), "active".into())
        ]
    );
}

#[tokio::test]
async fn o_home_change_adopts_idle_gateway_session_pg() {
    use crate::services::{session_host, tui_prompt_dedupe::binding_context::PreparedIncarnation};
    let _config = install(|_| {});
    let _instance = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        "mac-a".as_ref(),
    );
    let f = Fixture::new("8486011").await;
    let owner = "idle-8486011";
    let binding =
        PreparedIncarnation::prepare_at("claude", owner, Some(8486011), None, false, None).unwrap();
    let marker = std::path::PathBuf::from(session_host::session_temp_path(owner, "spawn_nonce"));
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, binding.context.execution_nonce).unwrap();
    std::fs::write(
        session_host::session_temp_path(owner, "host_kind"),
        "herdr_core",
    )
    .unwrap();
    sqlx::query("INSERT INTO sessions(session_key,provider,status,channel_id,instance_id) VALUES($1,'claude','idle',$2,'mac-a')")
        .bind(format!("fixture:{owner}")).bind(&f.channel).execute(&f.pool).await.unwrap();
    let _boot = home_boot(&f.channel, Some("mac-b"));
    let pending = forwarded(&f, &home_input(&f.channel)).await;
    finish_switch(&f, pending, "mac-a", "mac-b").await;
    f.finish().await;
}

#[tokio::test]
async fn o_home_change_moves_active_worker_pg() {
    let _config = install(|_| {});
    let f = Fixture::new("8486012").await;
    sqlx::query("INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,capabilities) SELECT 'mac-c',status,NOW(),capabilities FROM worker_nodes WHERE instance_id='mac-b'")
        .execute(&f.pool).await.unwrap();
    let mut ctx = home_input(&f.channel);
    let _mode = ParentMode::set(8486012, Mode::Stream);
    ctx.mode = IntakeRoutingMode::Enforce;
    let first = home_boot(&f.channel, Some("mac-b"));
    done(&f, forwarded(&f, &ctx).await).await;
    drop(first);
    let _boot = home_boot(&f.channel, Some("mac-c"));
    ctx.user_msg_id = "10001";
    let pending = forwarded(&f, &ctx).await;
    finish_switch(&f, pending, "mac-b", "mac-c").await;
    f.finish().await;
}

#[tokio::test]
async fn o_home_change_accepts_completed_fallback_history_pg() {
    let _config = install(active("8486013"));
    let f = Fixture::new("8486013").await;
    offline(&f, "mac-a").await;
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, &f.channel);
    ctx.leader_instance_id = "mac-b";
    let previous = forwarded(&f, &ctx).await;
    assert_eq!(row(&f, previous).await.0, "admitted");
    done(&f, previous).await;
    reinstall(|_| {});
    let _boot = home_boot(&f.channel, Some("mac-b"));
    let mut next = home_input(&f.channel);
    next.user_msg_id = "10002";
    let pending = forwarded(&f, &next).await;
    assert_eq!(
        row(&f, pending).await,
        ("admitted".into(), "mac-b".into(), Some(0))
    );
    f.finish().await;
}

#[tokio::test]
async fn o_home_change_removal_fences_worker_before_gateway_return_pg() {
    use crate::services::tui_o::ownership::execution;
    let _config = install(|_| {});
    let f = Fixture::new("8486014").await;
    let mut ctx = home_input(&f.channel);
    let _mode = ParentMode::set(8486014, Mode::Stream);
    ctx.mode = IntakeRoutingMode::Enforce;
    let first = home_boot(&f.channel, Some("mac-b"));
    done(&f, forwarded(&f, &ctx).await).await;
    drop(first);
    let _boot = home_boot(&f.channel, None);
    let observed = execution::read_observation(&f.pool, "claude", 8486014, "mac-a").await;
    assert!(observed.is_err());
    use crate::services::tui_o::cutover;
    cutover::boot_snapshot()
        .unwrap()
        .install_execution_observation(8486014, observed);
    assert!(cutover::intake_route::unread_writer("claude", 8486014).is_none());
    assert!(cutover::intake_route::worker_required("claude"));
    ctx.user_msg_id = "10003";
    let pending = forwarded(&f, &ctx).await;
    finish_switch(&f, pending, "mac-b", "mac-a").await;
    assert_eq!(
        execution::read(&f.pool, "claude", 8486014, "mac-a")
            .await
            .unwrap()
            .unwrap()
            .generation,
        1
    );
    f.finish().await;
}

#[tokio::test]
async fn o_home_change_drains_when_worker_recovers_pg() {
    let _config = install(|_| {});
    let f = Fixture::new("8486015").await;
    let _boot = home_boot(&f.channel, Some("mac-b"));
    offline(&f, "mac-b").await;
    let pending = forwarded(&f, &home_input(&f.channel)).await;
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    assert_eq!(row(&f, pending).await.0, "held");
    sqlx::query("UPDATE worker_nodes SET last_heartbeat_at=NOW() WHERE instance_id='mac-b'")
        .execute(&f.pool)
        .await
        .unwrap();
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    assert_eq!(
        row(&f, pending).await,
        ("admitted".into(), "mac-b".into(), Some(0))
    );
    f.finish().await;
}

#[tokio::test]
async fn routine_channel_honors_node_override_without_dispatch_pg() {
    let _config = install(|_| {});
    let f = Fixture::new("8484001").await;
    sqlx::query("UPDATE agents SET default_execution_node_id=NULL WHERE id='custody-agent'")
        .execute(&f.pool)
        .await
        .unwrap();
    f.home(&OwnerIdentity::new("claude", &f.channel), Some("mac-b"))
        .await;
    let target = || routine_execution_target(&f.pool, "claude", &f.channel, "mac-a", false);
    assert_eq!(target().await.unwrap().as_deref(), Some("mac-b"));
    offline(&f, "mac-b").await;
    assert_eq!(target().await.unwrap(), None);
    let writes: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM intake_outbox) + (SELECT count(*) FROM audit_logs WHERE entity_type='task_dispatch')",
    ).fetch_one(&f.pool).await.unwrap();
    assert_eq!(writes, 0);
    f.finish().await;
}

#[tokio::test]
async fn routine_channel_follows_unadopted_live_session_pg() {
    let _config = install(active("8484002"));
    let f = Fixture::new("8484002").await;
    sqlx::query("INSERT INTO sessions(session_key,provider,status,channel_id,instance_id,last_heartbeat) VALUES('claude:mac-b:8484002','claude','idle',$1,'mac-b',NOW())")
        .bind(&f.channel).execute(&f.pool).await.unwrap();
    let target = routine_execution_target(&f.pool, "claude", &f.channel, "mac-a", false)
        .await
        .unwrap();
    assert_eq!(target.as_deref(), Some("mac-b"));
    f.finish().await;
}
