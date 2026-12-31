use super::pg_tests::{
    ctx_for_channel, seed_agent_with_preference, seed_session_owner,
    seed_worker_node_with_capabilities,
};
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::tui_o::cutover::{intake_route::test_probe, test_override};
use serde_json::json;

const O: &str = "4370001";
const LEGACY: &str = "4370002";
const RUNNER: &str = "runner-4370";

#[tokio::test(flavor = "current_thread")]
async fn required_node_reports_mismatched_auth_profile() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let path = crate::runtime_layout::org_schema_path(root.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        r#"version: 1
provider_auth_profiles:
  foreign: {provider: claude, cswap_account: fixture}
agents:
  bad: {display_name: Bad, provider: codex, auth_profile: foreign}
"#,
    )
    .unwrap();
    let pool = PgPool::connect_lazy_with(Default::default());
    let ctx = Placement {
        provider: "codex",
        channel_id: "61018516",
        mode: IntakeRoutingMode::Enforce,
        ..Default::default()
    };
    ctx.agent
        .set(Some(("bad".into(), "codex".into(), vec![])))
        .unwrap();
    ctx.nodes.set(vec![]).unwrap();
    let requirements = ExecutionRequirements {
        nodes: vec![RUNNER.into()],
        ..Default::default()
    };
    let decision = placement::route_by_preference(&pool, &ctx, &requirements, None)
        .await
        .err()
        .unwrap();
    assert!(blocked(&decision).contains("foreign"), "{decision:?}");
}

async fn outbox_rows(pool: &PgPool, channel: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM intake_outbox WHERE channel_id = $1")
        .bind(channel)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn blocked(decision: &IntakeRouterDecision) -> &str {
    match decision {
        IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::RoutingDependencyFailed { detail },
        } => detail,
        other => panic!("expected a routing block, got {other:?}"),
    }
}

fn forwarded_to_runner(decision: &IntakeRouterDecision) -> bool {
    matches!(decision, IntakeRouterDecision::Forwarded { target_instance_id, .. } if target_instance_id == RUNNER)
}

#[tokio::test(flavor = "current_thread")]
async fn an_o_channel_is_placed_only_on_its_ready_gateway_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let worker = json!({"intake_worker": {"enabled": true, "providers": ["claude"],
        "features": ["preserve_on_cancel_v1"]}});
    seed_worker_node_with_capabilities(&pool, RUNNER, json!([]), "online", worker).await;
    for channel in [O, LEGACY] {
        seed_agent_with_preference(&pool, &format!("agent-{channel}"), channel, json!([])).await;
        let key = format!("claude-{channel}");
        seed_session_owner(&pool, &key, "claude", channel, RUNNER, "idle").await;
    }
    let route =
        async |mode, channel| try_route_intake(&pool, &ctx_for_channel(mode, channel)).await;
    let _selected = test_override::force_channels(&[(O.parse().unwrap(), ClaudeTui)]).with_screen();

    let not_ready = test_probe::answers(&[false]);
    let held = route(IntakeRoutingMode::Disabled, O).await;
    assert!(
        blocked(&held).contains("gateway"),
        "held before the local fallback"
    );
    let local = route(IntakeRoutingMode::Disabled, LEGACY).await;
    let hook_disabled = RanLocalReason::HookDisabled;
    assert_eq!(
        local,
        IntakeRouterDecision::RanLocal {
            reason: hook_disabled
        }
    );
    drop(not_ready);

    let ready = test_probe::answer_with(|_| true);
    let refused = route(IntakeRoutingMode::Enforce, O).await;
    assert_eq!(
        refused,
        IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::Transient(TransientIntake::ExecutionRead)
        },
        "an off-gateway placement waits for the gateway instead of being refused"
    );
    assert_eq!(
        outbox_rows(&pool, O).await,
        0,
        "no row assigned off the gateway"
    );
    sqlx::query("DELETE FROM sessions WHERE channel_id = $1")
        .bind(O)
        .execute(&pool)
        .await
        .unwrap();
    let mut configured_off = ctx_for_channel(IntakeRoutingMode::Enforce, O);
    configured_off.node_override_instance_id = Some(RUNNER);
    let misplaced = try_route_intake(&pool, &configured_off).await;
    assert!(blocked(&misplaced).contains(RUNNER), "{misplaced:?}");
    assert_eq!(outbox_rows(&pool, O).await, 0);
    let legacy = route(IntakeRoutingMode::Enforce, LEGACY).await;
    assert!(forwarded_to_runner(&legacy), "{legacy:?}");
    drop(ready);

    pool.close().await;
    fixture.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn agy_home_keeps_intake_despite_live_foreign_session_pg() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::agy_home_keeps_intake_despite_live_foreign_session_pg"
    )) {
        return;
    }
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, O);
    ctx.provider = "antigravity";
    let worker = json!({"intake_worker": {"enabled": true, "providers": [ctx.provider],
        "features": ["preserve_on_cancel_v1"]}});
    seed_worker_node_with_capabilities(&pool, RUNNER, json!([]), "online", worker).await;
    seed_session_owner(&pool, "agy-4370001", ctx.provider, O, RUNNER, "idle").await;
    let config = serde_json::from_value(json!({
        "server": {},
        "cluster":{"enabled":true,"instance_id":ctx.leader_instance_id,"gateway_preferred_instance_id":ctx.leader_instance_id},
        "agents":[{"id":"one","name":"One","channels":{"agy":O}}],
        "agy_acp":{"enabled":true},
        "tui_o":{"writer":{"channels":[4370001],"all_tui":false}}
    })).unwrap();
    crate::services::agy_acp::install(&config);
    let _boot = test_override::force_boot(
        crate::services::tui_o::channel_policy::BootChannels::validate(&config).unwrap(),
    );
    assert!(matches!(
        resolve_session_owner(&pool, ctx.provider, O, ctx.leader_instance_id, 60, false)
            .await
            .unwrap(),
        SessionOwnerResolution::LiveForeign { .. }
    ));
    let decision = try_route_intake(&pool, &ctx).await;
    assert!(
        matches!(decision, IntakeRouterDecision::RanLocal { .. }),
        "{decision:?}"
    );
    assert_eq!(outbox_rows(&pool, O).await, 0);
    assert_eq!(
        routine_placement::resolve_channel(&pool, ctx.provider, O, RUNNER, false)
            .await
            .unwrap(),
        None
    );
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn new_thread_inheriting_off_gateway_labels_waits_until_placement_recovers_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let child = "4370003";
    let labels = json!(["thread-worker"]);
    seed_agent_with_preference(&pool, "parent", O, labels.clone()).await;
    let worker = json!({"intake_worker": {"enabled": true, "providers": ["claude"],
        "features": ["preserve_on_cancel_v1"]}});
    seed_worker_node_with_capabilities(&pool, RUNNER, labels, "online", worker).await;
    let _selected = test_override::force_channels(&[(O.parse().unwrap(), ClaudeTui)]).with_screen();
    let thread = crate::domain::channel::ChannelInfo::thread_for_test(
        child.parse().unwrap(),
        O.parse().unwrap(),
    );
    assert!(crate::services::tui_o::cutover::record_thread_child(
        &thread
    ));
    let _ready = test_probe::answer_with(|_| true);
    let mut input = ctx_for_channel(IntakeRoutingMode::Enforce, child);
    let parent =
        crate::services::tui_o::cutover::writer_policy_channel(thread.id.get()).to_string();
    assert_eq!(parent, O);
    input.policy_channel_id = &parent;
    assert_eq!(
        try_route_intake(&pool, &input).await,
        IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::Transient(TransientIntake::ExecutionRead)
        }
    );
    assert_eq!(outbox_rows(&pool, child).await, 0);
    sqlx::query("UPDATE worker_nodes SET status='offline' WHERE instance_id=$1")
        .bind(RUNNER)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        try_route_intake(&pool, &input).await,
        IntakeRouterDecision::RanLocal {
            reason: RanLocalReason::NoEligibleWorker
        }
    );
    assert_eq!(outbox_rows(&pool, child).await, 0);
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn preferred_node_applies_to_an_agy_channel_bound_only_by_provider_channels_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let (legacy, mapped) = ("9307401", "9307402");
    let labels = json!(["preferred"]);
    seed_agent_with_preference(&pool, "two-ai", legacy, labels.clone()).await;
    sqlx::query("UPDATE agents SET provider_channels = $1 WHERE id = 'two-ai'")
        .bind(json!({"claude": legacy, "antigravity": mapped}))
        .execute(&pool)
        .await
        .unwrap();
    let worker = json!({"intake_worker": {"enabled": true, "providers": ["antigravity"],
        "features": ["preserve_on_cancel_v1"]}});
    seed_worker_node_with_capabilities(&pool, RUNNER, labels, "online", worker).await;
    let mut decisions = Vec::new();
    for channel in [legacy, mapped] {
        let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, channel);
        ctx.provider = "antigravity";
        decisions.push(try_route_intake(&pool, &ctx).await);
    }
    pool.close().await;
    fixture.drop().await;
    assert!(forwarded_to_runner(&decisions[0]), "legacy: {decisions:?}");
    assert!(forwarded_to_runner(&decisions[1]), "mapped: {decisions:?}");
}
