use super::*;
use crate::domain::ids::ChannelId;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::chat::status::{HealthStatus, attach_turn_presence_unknown};
use crate::services::chat::watch::supervisor::{self, tests::LiveSupervisor};
use crate::services::cluster::{intake_router_hook::owner_record, node_registry};
use crate::services::tui_o::{cutover, ownership::execution, turn_mode::TestConfirmation};
use std::time::Duration;
use tokio::time::Instant;

async fn observe(supervisor: &LiveSupervisor, id: u64, expected: &str) {
    supervisor
        .tick_at(Instant::now() - Duration::from_secs(65))
        .await;
    let mut status = HealthStatus::Healthy;
    let mut body = serde_json::json!({});
    attach_turn_presence_unknown(&mut status, &mut Vec::new(), &mut body, true);
    let degraded = body["turn_presence_unknown"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["channel_id"] == id.to_string());
    assert_eq!(degraded, expected == "unknown", "{body}");
    if degraded {
        assert_eq!(status, HealthStatus::Degraded);
    }
    assert_eq!(supervisor.state()["activity"], expected);
}

async fn route_thread(rig: &Rig, parent: u64) -> cutover::test_override::ChannelsGuard {
    let id = rig.channel.get();
    let channels = cutover::test_override::force_channels(&[(parent, ClaudeTui), (id, ClaudeTui)])
        .with_screen();
    let remote = execution::read_observation(rig.pool(), "claude", id, "hub")
        .await
        .unwrap_err();
    cutover::boot_snapshot()
        .unwrap()
        .suspend_execution_observation("claude", id, remote);
    assert_eq!(
        cutover::intake_route::remote_writer("claude", id)
            .unwrap()
            .owner,
        "test-node"
    );
    assert!(cutover::intake_route::remote_writer("claude", parent).is_none());
    channels
}

async fn claim(rig: &Rig) {
    let mut tx = rig.pool().begin().await.unwrap();
    let id = owner_record::OwnerIdentity::new("claude", &rig.channel.to_string());
    let outcome = owner_record::acquire_owner_in_tx(&mut tx, &id, "test-node")
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        owner_record::AcquireOutcome::AcquiredLocal { .. }
    ));
    tx.commit().await.unwrap();
}

#[test]
fn hub_follows_thread_owner_during_work_and_after_completion_pg() {
    let (id, parent) = (71_343_810, 71_343_811);
    let core = FakeCore::start(crate::services::session_host::HostKind::HerdrCore);
    presence_runtime(id).block_on(async {
        let rig = Rig::new(id, true, false).await;
        let (_path, _thread) = open_osc_thread(&rig, &core, parent).await;
        claim(&rig).await;
        let hub = crate::services::chat::make_shared_data_for_tests_with_storage(Some(
            rig.pool().clone(),
        ));
        for (signal, expected) in [("working", "busy"), ("done", "idle")] {
            {
                let owner = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, id);
                core.world().sessions[1].report(signal);
                observe(&owner, id, expected).await;
                node_registry::publish_presence_for_tests(rig.pool(), &rig.config)
                    .await
                    .unwrap();
            }
            let _hosts =
                crate::config::session_hosts::force_for_test(Some("hub"), &[(parent, "hub")]);
            let _route = route_thread(&rig, parent).await;
            let follower = LiveSupervisor::new(hub.clone(), ProviderKind::Claude, id);
            observe(&follower, id, expected).await;
            assert!(supervisor::snapshot().get(id.to_string()).is_none());
        }
    });
}

#[tokio::test(flavor = "current_thread")]
async fn unavailable_thread_owner_still_degrades_health_pg() {
    let (id, parent) = (71_343_812, 71_343_813);
    let rig = Rig::new(id, false, false).await;
    let _thread = force_relation_for_test(id, Relation::Child { parent });
    let _confirmed = TestConfirmation::new(id);
    claim(&rig).await;
    let _route = route_thread(&rig, parent).await;
    let hub = LiveSupervisor::new(rig.shared.clone(), ProviderKind::Claude, id);
    observe(&hub, id, "unknown").await;
}

#[tokio::test(flavor = "current_thread")]
async fn retired_direct_thread_clears_only_the_observed_conversation_pg() {
    retired_thread_on_hub(71_343_814, false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn hub_keeps_confirmed_end_after_presence_expires_pg() {
    retired_thread_on_hub(71_343_816, true).await;
}

async fn retired_thread_on_hub(id: u64, active_owner: bool) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, bind_pg, install_pending_pg, load_hosted_execution_pg,
        record_launch_evidence_pg, retire_turn_pg, test_support,
    };
    let parent = id + 1;
    let mut rig = Rig::new(parent, false, false).await;
    let channel = ChannelId::new(id);
    crate::services::chat::session_runtime::remember_thread_parent_for_tests(channel, rig.channel);
    rig.channel = channel;
    let _thread = force_relation_for_test(id, Relation::Child { parent });
    let _confirmed = TestConfirmation::new(id);
    let provider = ProviderKind::Claude;
    let owner = HostedOwner {
        provider: provider.as_str().into(),
        discord_token_hash: rig.shared.token_hash.clone(),
        channel_id: id.to_string(),
        logical_key: rig.name(),
        owner_node: "test-node".into(),
        runtime_root: rig.root.path().display().to_string(),
    };
    let key = adk_session::build_namespaced_session_key(
        &rig.shared.token_hash,
        &provider,
        &owner.logical_key,
    );
    let pool = rig.pool();
    test_support::seed_session_row_hashed(pool, &key, id, &rig.shared.token_hash, None).await;
    let row = async || {
        let HostedLookup::Found(row) =
            load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await
        else {
            panic!("missing thread session")
        };
        row
    };
    let nonce = "direct-thread";
    let mut pending = test_support::pending(&owner, nonce);
    pending.direct = true;
    pending.launch = None;
    pending.source_ref.initial_source = Some("relay".into());
    install_pending_pg(pool, &row().await, pending)
        .await
        .unwrap();
    record_launch_evidence_pg(
        pool,
        &row().await,
        &owner,
        nonce,
        None,
        test_support::expected(nonce, 100),
    )
    .await
    .unwrap();
    bind_pg(pool, &row().await, &owner, nonce).await.unwrap();
    let core = &rig.shared.core;
    core.lock()
        .await
        .session_entry(channel)
        .restore_provider_session(Some("first".into()));
    let read = || reading_now(&rig.shared, &provider, channel);
    assert_ne!(read().await.observed.activity, Activity::Idle);
    retire_turn_pg(pool, &row().await, &owner, nonce, Some(None))
        .await
        .unwrap();
    let stale = read().await;
    assert_eq!(stale.observed.activity, Activity::Idle);
    core.lock()
        .await
        .session_entry(channel)
        .restore_provider_session(Some("second".into()));
    assert!(stale.publish_if_current(|| ()).await.is_none());
    assert_eq!(
        core.lock().await.sessions[&channel].session_id.as_deref(),
        Some("second")
    );
    let local = LiveSupervisor::new(rig.shared.clone(), provider.clone(), id);
    observe(&local, id, "idle").await;
    assert!(core.lock().await.sessions[&channel].session_id.is_none());
    drop(local);
    let _hosts = crate::config::session_hosts::force_for_test(Some("hub"), &[(parent, "hub")]);
    let hub = crate::services::chat::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    {
        let _channels =
            cutover::test_override::force_channels(&[(parent, ClaudeTui), (id, ClaudeTui)])
                .with_screen();
        let follower = LiveSupervisor::new(hub.clone(), provider.clone(), id);
        observe(&follower, id, "idle").await;
    }
    hub.core
        .lock()
        .await
        .session_entry(channel)
        .restore_provider_session(Some("previous-hub-session".into()));
    execution::tests::admission(pool, "claude", id, &owner.owner_node).await;
    let _channels = route_thread(&rig, parent).await;
    if active_owner {
        node_registry::publish_presence_for_tests(pool, &rig.config)
            .await
            .unwrap();
        let nodes = node_registry::list_worker_nodes(pool, 60).await.unwrap();
        assert!(
            nodes
                .iter()
                .any(|node| node["instance_id"] == owner.owner_node && node["status"] == "online")
        );
        assert_eq!(
            node_registry::channel_presence(pool, &owner.owner_node, id, 60)
                .await
                .unwrap(),
            None
        );
        let follower = LiveSupervisor::new(hub, provider, id);
        observe(&follower, id, "idle").await;
        return;
    }
    sqlx::query(
        "UPDATE intake_session_owners SET status='released'
         WHERE provider=$1 AND raw_channel_id=$2 AND owner_instance_id=$3 AND status='active'",
    )
    .bind(&owner.provider)
    .bind(&owner.channel_id)
    .bind(&owner.owner_node)
    .execute(pool)
    .await
    .unwrap();
    let released = execution::read_observation(pool, "claude", id, "hub")
        .await
        .unwrap_err();
    assert_eq!(
        released.reason,
        "managed channel has no active execution owner"
    );
    assert!(released.remote_owner.is_none());
    cutover::boot_snapshot()
        .unwrap()
        .suspend_execution_observation("claude", id, released);
    let follower = LiveSupervisor::new(hub.clone(), provider, id);
    observe(&follower, id, "idle").await;
    assert!(
        hub.core.lock().await.sessions[&channel]
            .session_id
            .is_none()
    );
}
