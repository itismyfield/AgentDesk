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
async fn input_fallback_cleanup_heads_never_promote_plan_less_custody_pg() {
    const CHANNEL: &str = "73369409";
    let _config = install(active(CHANNEL));
    let f = Fixture::new(CHANNEL).await;
    offline(&f, "mac-a").await;
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, CHANNEL);
    ctx.leader_instance_id = "mac-b";
    let first = forwarded(&f, &ctx).await;
    done(&f, first).await;
    sqlx::query("UPDATE worker_nodes SET last_heartbeat_at=NOW() WHERE instance_id='mac-a'")
        .execute(&f.pool)
        .await
        .unwrap();
    ctx.user_msg_id = "10000";
    let second = forwarded(&f, &ctx).await;
    sqlx::query("UPDATE intake_session_owners SET routing_cleanup_deadline=NOW()-INTERVAL '1 second' WHERE generation=0")
        .execute(&f.pool).await.unwrap();
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    assert_eq!(
        row(&f, second).await,
        ("admitted".into(), "mac-a".into(), Some(1))
    );
    let payload = owner_record::output::tests::payload(CHANNEL, "7336940902", "mac-a");
    let bare = owner_record::custody::stage(
        &f.pool,
        owner_record::custody::StageRequest {
            payload: &payload,
            home_revision: 0,
            wait_generation: Some(1),
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    done(&f, second).await;
    cleanup::advance_pending(&f.pool, "claude").await.unwrap();
    assert_eq!(
        (row(&f, bare).await.0, planned_target(&f, bare).await),
        ("admitted".into(), Some("mac-a".into())),
        "custody without a saved plan is planned before cleanup history promotes it"
    );
    f.finish().await;
}

async fn planned_target(f: &Fixture, id: i64) -> Option<String> {
    sqlx::query_scalar("SELECT routing_plan->>'target' FROM intake_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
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
        assert_eq!(native["host"], "herdr");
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
    std::fs::write(session_host::session_temp_path(owner, "host_kind"), "herdr").unwrap();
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
    let first = home_boot(&f.channel, Some("mac-b"));
    done(&f, forwarded(&f, &ctx).await).await;
    drop(first);
    let _boot = home_boot(&f.channel, None);
    let observed =
        execution::read_observation(&f.pool, "claude", 8486014, "mac-a", || Ok(false)).await;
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
        execution::read(&f.pool, "claude", 8486014, "mac-a", || Ok(false))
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

#[tokio::test]
async fn node_choice_moves_without_revoking_direct_session_or_unknown_cleanup_pg() {
    let _config = install(|_| {});
    let f = Fixture::new("8486018").await;
    let id = OwnerIdentity::new("claude", &f.channel);
    let _boot = home_boot(&f.channel, None);
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("mac-a"),
        &[(f.channel.parse().unwrap(), "mac-a"), (123, "mac-b")],
    );
    let mut ctx = home_input(&f.channel);
    f.home(&id, Some("mac-b")).await;
    sqlx::query("INSERT INTO sessions(session_key,provider,status,channel_id,instance_id) VALUES('fixture:direct','claude','idle',$1,'mac-a')")
        .bind(&f.channel).execute(&f.pool).await.unwrap();
    assert!(matches!(
        try_route_intake(&f.pool, &ctx).await,
        IntakeRouterDecision::Blocked {
            reason: IntakeBlockedReason::Transient(TransientIntake::ExecutionRead)
        }
    ));
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM intake_outbox WHERE channel_id=$1")
        .bind(&f.channel)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    sqlx::query("UPDATE sessions SET status='disconnected' WHERE session_key='fixture:direct'")
        .execute(&f.pool)
        .await
        .unwrap();
    let first = forwarded(&f, &ctx).await;
    assert_eq!(
        row(&f, first).await,
        ("admitted".into(), "mac-b".into(), Some(0))
    );
    done(&f, first).await;
    f.home(&id, None).await;
    ctx.user_msg_id = "10002";
    let pending = forwarded(&f, &ctx).await;
    let work = cleanup::due(&f.pool, "claude", "mac-b")
        .await
        .unwrap()
        .pop()
        .unwrap();
    let claim = cleanup::claim(&f.pool, &work).await.unwrap().unwrap();
    assert!(
        cleanup::respond(&f.pool, &claim, cleanup::Response::NeedsOperator)
            .await
            .unwrap()
    );
    assert!(!cleanup::advance(&f.pool, work.id).await.unwrap());
    assert_eq!(row(&f, pending).await.0, "held");
    let active: String = sqlx::query_scalar("SELECT owner_instance_id FROM intake_session_owners WHERE raw_channel_id=$1 AND status='active'")
        .bind(&f.channel).fetch_one(&f.pool).await.unwrap();
    assert_eq!(active, "mac-b");
    f.finish().await;
}

#[tokio::test]
async fn node_choice_confirmed_end_returns_to_gateway_pg() {
    let _config = install(|_| {});
    let f = Fixture::new("8486019").await;
    let id = OwnerIdentity::new("claude", &f.channel);
    let _boot = home_boot(&f.channel, None);
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("mac-a"),
        &[(f.channel.parse().unwrap(), "mac-a"), (123, "mac-b")],
    );
    let mut ctx = home_input(&f.channel);
    f.home(&id, Some("mac-b")).await;
    let first = forwarded(&f, &ctx).await;
    assert_eq!(
        row(&f, first).await,
        ("admitted".into(), "mac-b".into(), Some(0))
    );
    f.home(&id, None).await;
    ctx.user_msg_id = "10003";
    let pending = forwarded(&f, &ctx).await;
    assert_eq!(row(&f, pending).await.0, "held");
    let old = cleanup::due(&f.pool, "claude", "mac-b")
        .await
        .unwrap()
        .pop()
        .unwrap();
    let claim = cleanup::claim(&f.pool, &old).await.unwrap().unwrap();
    assert!(
        cleanup::respond(&f.pool, &claim, cleanup::Response::Busy)
            .await
            .unwrap()
    );
    assert!(!cleanup::advance(&f.pool, old.id).await.unwrap());
    assert_eq!(
        row(&f, first).await,
        ("admitted".into(), "mac-b".into(), Some(0))
    );
    done(&f, first).await;
    sqlx::query("UPDATE intake_session_owners SET routing_cleanup_next=NOW() WHERE id=$1")
        .bind(old.id)
        .execute(&f.pool)
        .await
        .unwrap();
    finish_switch(&f, pending, "mac-b", "mac-a").await;
    f.finish().await;
}
