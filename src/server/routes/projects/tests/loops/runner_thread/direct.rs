use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    self as execution, ExpectedExecution, HostedCasOutcome::Written, HostedLookup, HostedLookupKey,
    HostedOwner, ProcessStamp, test_support,
};
use crate::db::intake_outbox as outbox;
use crate::services::cluster::intake_router_hook::owner_record::{cleanup, input_start};

#[tokio::test]
async fn stop_before_first_prompt_releases_pending_direct_pg() {
    Box::pin(stop_direct(false, false, None)).await;
}

#[tokio::test]
async fn stop_after_direct_agy_exit_unlocks_project_pg() {
    for interrupted in [false, true] {
        Box::pin(stop_direct(true, interrupted, None)).await;
    }
}

#[tokio::test]
async fn stop_after_direct_agy_exit_with_configured_seat_unlocks_project_pg() {
    for seat in ["gateway", "worker"] {
        Box::pin(stop_direct(true, false, Some(seat))).await;
    }
}

async fn stop_direct(bound: bool, interrupted: bool, close_seat: Option<&str>) {
    let (node, provider, parent) = ("worker", "antigravity", 4444);
    let world = World::worker_sessions(node).await;
    let (mut world, config) = assigned_stage(world, provider, parent, node).await;
    let _local = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        node.as_ref(),
    );
    let _agy = crate::services::agy_acp::relay::steering_tests::enable();
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let boot = BootChannels::validate(&config).unwrap();
    let _boot = cutover::test_override::force_boot(boot.clone());
    assert!(crate::services::session_host::operation_policy::terminate_enabled());
    world.busy.store(true, Ordering::SeqCst);
    wake_worker(&world).await;
    assert!(!world.busy.load(Ordering::SeqCst));
    let site = &world.site;
    let run = site.get("/project-runs").await["runs"][0].take();
    assert_eq!(run["state"], "consumed");
    assert!(run["evidence"]["turn_id"].is_null());
    let thread = run["evidence"]["thread_id"].as_str().unwrap();
    let child = thread.parse::<u64>().unwrap();
    let pool = &site.pool;
    let kind = ProviderKind::Antigravity;
    let mut shared =
        chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    Arc::get_mut(&mut shared).unwrap().provider = kind.clone();
    shared.settings.write().await.provider = kind.clone();
    chat::host_teardown_gate::test_support::allow_channels(&shared, &[parent, child]).await;
    let registry = site.state.health_registry.as_ref().unwrap();
    registry.register(provider.into(), shared.clone()).await;
    let owner = HostedOwner {
        provider: provider.into(),
        discord_token_hash: shared.token_hash.clone(),
        channel_id: thread.into(),
        logical_key: kind.build_tmux_session_name(&format!("{parent}-t{thread}")),
        owner_node: node.into(),
        runtime_root: crate::config::runtime_root().unwrap().display().to_string(),
    };
    let key = execution::derive::build_namespaced_session_key(
        &shared.token_hash,
        &kind,
        node,
        &owner.logical_key,
    );
    let hook = json!({"session_key":key, "instance_id":node, "name":parent.to_string(),
        "provider":provider, "channel_id":thread, "thread_channel_id":thread,
        "identity_kind":"discord_channel", "discord_token_hash":shared.token_hash, "status":"idle"});
    site.done("POST", "/dispatched-sessions/webhook", hook)
        .await;
    let row = async || {
        let lookup =
            execution::load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await;
        let HostedLookup::Found(row) = lookup else {
            panic!("missing session")
        };
        row
    };
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let mut pending = test_support::pending(&owner, &nonce);
    pending.direct = true;
    pending.launch = None;
    pending.source_ref.initial_source =
        Some(format!("{nonce}:{}/ar/{nonce}/relay", owner.runtime_root));
    assert_eq!(
        execution::install_pending_pg(pool, &row().await, pending)
            .await
            .unwrap(),
        Written
    );
    let process = ProcessStamp {
        pid: 10_000_000,
        start: "1700000000".into(),
    };
    let stamp = ExpectedExecution::created(&owner, &nonce, process);
    assert_eq!(
        execution::record_launch_evidence_pg(pool, &row().await, &owner, &nonce, None, stamp)
            .await
            .unwrap(),
        Written
    );
    if bound {
        assert_eq!(
            execution::bind_pg(pool, &row().await, &owner, &nonce)
                .await
                .unwrap(),
            Written
        );
    }
    let project = "/projects/remote";
    assert_eq!(
        site.get(project).await["project"]["controls"]["sessions"],
        1
    );
    super::super::ready_input_worker(pool, node, provider).await;
    let text = "로그인 후 이어 주세요";
    let (delivery, input) =
        route_input(pool, provider, child, parent, "940000007438131", text).await;
    let read = async || {
        input_start::admit_source(
            pool,
            &input,
            None,
            None,
            cutover::intake_route::input_writer,
        )
        .await
        .unwrap()
        .unwrap()
    };
    assert_eq!(read().await.routing_state, "admitted");
    site.done(
        "POST",
        "/projects/remote/stop",
        json!({"mode":"immediate","reason":"점검"}),
    )
    .await;
    let leader = Engine {
        node: "here".into(),
        ..tick_engine(&world, Some(world.bots()))
    };
    let tick = async || {
        chat::local_api::with_scoped_for_tests(world.port, None, leader.tick(&config))
            .await
            .unwrap();
    };
    tick().await;
    assert_eq!(read().await.routing_state, "held");
    assert!(read().await.waiting);
    let claim = || outbox::claim_pending_for_target(pool, node, provider, "consumer");
    cleanup::advance_pending(pool, provider).await.unwrap();
    assert!(claim().await.unwrap().is_none());
    if interrupted {
        assert_eq!(
            execution::retire_before_disconnect_pg(pool, &row().await, &owner, &nonce)
                .await
                .unwrap(),
            Written
        );
        assert!(row().await.disconnected_retired().is_none());
    }
    wake_worker(&world).await;
    if let Some(seat) = close_seat {
        use crate::services::session_host::{
            surface_policy::{Relation, force_relation_for_test},
            thread_host::{PolicyHost, parent_policy},
        };
        use chat::session_termination::retired_recovery::check_child_clear;
        let _closing = crate::config::session_hosts::force_for_test(Some(node), &[(parent, seat)]);
        boot.install_execution(child, None);
        let _relation = force_relation_for_test(child, Relation::Child { parent });
        assert!(
            matches!(parent_policy(child), PolicyHost::Hosted { endpoint, via_parent: Some(id) }
            if id == parent && endpoint.execution_node == seat)
        );
        let before = row().await;
        assert!(matches!(&before.record, execution::HostedRecord::Known(r)
            if r.state == execution::HostedState::Bound && r.direct && r.location.is_none()));
        assert_eq!(site.get(project).await["project"]["control"], "stopping");
        let refusal = Err("local owner or endpoint differs".to_owned());
        assert_eq!(
            check_child_clear("different-hash", pool, &before).await,
            refusal
        );
        {
            let _foreign =
                crate::config::session_hosts::force_for_test(Some("elsewhere"), &[(parent, seat)]);
            assert_eq!(
                check_child_clear(&shared.token_hash, pool, &before).await,
                refusal
            );
        }
        {
            let other = world.tools.path().join("different-root");
            let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                &other,
            );
            assert_eq!(
                check_child_clear(&shared.token_hash, pool, &before).await,
                refusal
            );
        }
        assert_eq!(row().await, before);
        tick().await;
    } else {
        tick().await;
    }
    let stopped = site.get(project).await["project"].take();
    let segment = crate::services::session_forwarding::encode_path_segment(&key);
    let force = format!("/sessions/{segment}/force-kill");
    let retry = async || {
        site.send("POST", &force, json!({"reason":"project stopped"}))
            .await
    };
    assert_eq!(
        stopped["control"], "stopped",
        "project did not stop on its own: {stopped}"
    );
    assert_eq!(stopped["controls"]["sessions"], 0);
    assert_eq!(
        row().await.disconnected_retired().unwrap().execution_nonce,
        nonce
    );
    let reply = retry().await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json());
    assert_eq!(reply.json()["queue_preserved"], true);
    let expire_retry = async || {
        let held = sqlx::query(
            "UPDATE intake_outbox d SET routing_not_before = NOW() - INTERVAL '1 second'
             FROM intake_outbox r WHERE d.id=$1 AND d.routing_state='held'
               AND d.routing_receipt_id=r.id AND r.replay_disposition='registered_not_started'",
        )
        .bind(delivery)
        .execute(pool)
        .await
        .unwrap();
        assert_eq!(held.rows_affected(), 1);
    };
    for _ in 0..2 {
        expire_retry().await;
        cleanup::advance_pending(pool, provider).await.unwrap();
        assert!(claim().await.unwrap().is_none());
        assert_eq!(read().await.routing_state, "held");
        assert_eq!(
            row().await.disconnected_retired().unwrap().execution_nonce,
            nonce
        );
    }
    let path = "/projects/remote/pipeline";
    let mut changed = site.get(path).await["pipeline"]["definition"].take();
    changed["roles"]["writer"] = json!([super::super::thread()]);
    let save = json!({"definition": changed, "expected_revision":1, "reason":"담당 변경"});
    site.done("PUT", path, save).await;
    site.done(
        "POST",
        "/projects/remote/items/design/repin",
        json!({"reason":"변경 반영"}),
    )
    .await;
    site.done(
        "POST",
        "/projects/remote/resume",
        json!({"reason":"입력 재개"}),
    )
    .await;
    cleanup::advance_pending(pool, provider).await.unwrap();
    let delivered = claim().await.unwrap().unwrap();
    assert_eq!(delivered.id, delivery);
    assert_eq!(delivered.user_text, text);
    assert!(
        outbox::mark_accepted(pool, delivery, "consumer")
            .await
            .unwrap()
    );
    assert!(
        outbox::mark_spawned(pool, delivery, "consumer")
            .await
            .unwrap()
    );
    let request = crate::services::cluster::intake_worker::test_executor::request(&delivered);
    let admit = adk_chat::services::chat::input::start::worker_replay_admission;
    assert_eq!(admit(&shared, &request, false).await, None);
    assert!(outbox::mark_done(pool, delivery, "consumer").await.unwrap());
    cleanup::advance_pending(pool, provider).await.unwrap();
    assert!(claim().await.unwrap().is_none());
    assert!(world.quiet());
    world.site.close().await;
}
