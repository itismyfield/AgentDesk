use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::tui_o::{channel_policy::BootChannels, ownership::GatewayOwnership};
use crate::test_support::wait::{WAIT_CAP, await_within};

#[tokio::test]
async fn owner_refresh_preserves_admission_when_runtime_pool_is_full_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_refresh_preserves_admission_when_runtime_pool_is_full_pg"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = await_within(TestPostgresDb::create(), WAIT_CAP).await;
    let pool = await_within(db.connect_and_migrate(), WAIT_CAP).await;
    let channel = 73_368_102;
    await_within(
        execution::tests::admission(&pool, "claude", channel, "mac-a"),
        WAIT_CAP,
    )
    .await;
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {"enabled": true, "instance_id": "mac-a", "gateway_preferred_instance_id": "mac-b"},
        "agents": [{"id": "custody-agent", "name": "owner", "channels": {"claude": {"id": channel.to_string(), "runtime": "tui"}}}],
        "tui_o": {"writer": {"channels": [channel]}}
    }))
    .unwrap();
    let channels = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    let provider = ProviderKind::Claude;
    let permit = || {
        cutover::boot_snapshot()
            .unwrap()
            .execution(channel)
            .unwrap()
            .permit
    };
    await_within(prepare(&provider, Some(&pool)), WAIT_CAP).await;
    assert!(permit().is_ok(), "prepare should admit the local owner");

    let mut checked_out = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        checked_out.push(await_within(pool.acquire(), WAIT_CAP).await.unwrap());
    }
    await_within(refresh(&provider, Some(&pool)), WAIT_CAP).await;
    let refreshed = permit();
    let health = pg_census::health_json(Some(&pool));

    drop(checked_out);
    drop(channels);
    await_within(pool.close(), WAIT_CAP).await;
    await_within(db.drop(), WAIT_CAP).await;
    assert_eq!(
        refreshed
            .expect("admission while the pool is full")
            .executor,
        "mac-a"
    );
    assert_eq!(health["owner_refresh"]["attempts"], 1);
    assert_eq!(health["owner_refresh"]["executions"], 1);
    assert_eq!(
        health["paths"]["owner_cleanup.execution_refresh"]["outcomes"]["success"],
        1
    );
}

#[tokio::test]
async fn owner_bootstrap_pg_snapshot_precedes_restore_for_all_runtime_roles() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_bootstrap_pg_snapshot_precedes_restore_for_all_runtime_roles"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 73368101;
    execution::tests::admission(&pool, "claude", channel, "mac-a").await;
    let config:crate::config::Config=serde_json::from_value(serde_json::json!({"server":{},
        "cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-b"},
        "agents":[{"id":"custody-agent","name":"owner","channels":{"claude":{"id":channel.to_string(),"runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[channel]}}})).unwrap();
    let _channels = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, custody};
    let mut competing = pool.begin().await.unwrap();
    custody::lock(
        &mut competing,
        &OwnerIdentity::new("claude", &channel.to_string()),
    )
    .await
    .unwrap();
    for role in ["gateway", "standby", "worker"] {
        prepare(&ProviderKind::Claude, Some(&pool)).await;
        let view = cutover::boot_snapshot()
            .unwrap()
            .execution(channel)
            .expect(role);
        let permit = view.permit.expect(role);
        assert_eq!(
            permit.gate().current(),
            GatewayOwnership::ExecutionOwned {
                epoch: 1,
                generation: 0
            }
        );
        assert!(
            cutover::boot_ownership()
                .iter()
                .any(|(id, _, candidate)| *id == channel && candidate.is_some()),
            "{role} restore must see the PG execution owner"
        );
    }
    competing.rollback().await.unwrap();
    pool.close().await;
    prepare(&ProviderKind::Claude, Some(&pool)).await;
    assert!(
        cutover::boot_snapshot()
            .unwrap()
            .execution(channel)
            .unwrap()
            .permit
            .is_err()
    );
    assert!(
        cutover::boot_ownership()
            .iter()
            .all(|(_, _, candidate)| candidate.is_none()),
        "PG read failure must close restoration"
    );
}

/// idle refresh ticks share one authority read instead of a transaction per channel,
/// and a channel admitted while idle is still observed on the very next tick.
#[tokio::test]
async fn i8468_idle_owner_refresh_reads_once_per_tick_and_sees_new_admission_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::i8468_idle_owner_refresh_reads_once_per_tick_and_sees_new_admission_pg"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = await_within(TestPostgresDb::create(), WAIT_CAP).await;
    let pool = await_within(db.connect_and_migrate(), WAIT_CAP).await;
    let (local, remote, fresh) = (73_368_201u64, 73_368_202u64, 73_368_203u64);
    await_within(
        execution::tests::admission(&pool, "claude", local, "mac-a"),
        WAIT_CAP,
    )
    .await;
    await_within(
        execution::tests::admission(&pool, "claude", remote, "mac-b"),
        WAIT_CAP,
    )
    .await;
    let agent = |id: &str, channel: u64| serde_json::json!({"id": id, "name": id, "channels": {"claude": {"id": channel.to_string(), "runtime": "tui"}}});
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {"enabled": true, "instance_id": "mac-a", "gateway_preferred_instance_id": "mac-b"},
        "agents": [agent("owner-a", local), agent("owner-b", remote), agent("owner-c", fresh)],
        "tui_o": {"writer": {"channels": [local, remote, fresh]}}
    }))
    .unwrap();
    let channels = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    let provider = ProviderKind::Claude;
    let view = |channel| cutover::boot_snapshot().unwrap().execution(channel);
    // Every per-channel owner read (one REPEATABLE READ tx) counts one refresh attempt.
    let reads = || pg_census::health_json(Some(&pool))["owner_refresh"]["attempts"].as_u64();
    let tick = || refresh(&provider, Some(&pool));
    await_within(tick(), WAIT_CAP).await;
    assert!(view(local).unwrap().permit.is_ok(), "local owner admitted");

    let before = reads().expect("owner refresh census");
    assert!(
        before >= 2,
        "the first tick reads the local and peer-owned channels"
    );
    for _ in 0..10 {
        await_within(tick(), WAIT_CAP).await;
    }
    let idle = reads().unwrap() - before;
    assert_eq!(
        idle, 0,
        "10 idle ticks over 3 channels opened per-channel reads"
    );
    assert!(view(local).unwrap().permit.is_ok());
    assert_eq!(
        view(remote).unwrap().permit.err().as_deref(),
        Some("channel execution owner is mac-b")
    );
    assert!(view(fresh).is_none(), "unmanaged channel stays unrouted");

    await_within(
        execution::tests::admission(&pool, "claude", fresh, "mac-a"),
        WAIT_CAP,
    )
    .await;
    await_within(tick(), WAIT_CAP).await;
    let admitted = view(fresh).map(|view| view.permit);

    drop(channels);
    await_within(pool.close(), WAIT_CAP).await;
    await_within(db.drop(), WAIT_CAP).await;
    assert_eq!(
        admitted
            .expect("next tick observes the new admission")
            .expect("new admission is local")
            .executor,
        "mac-a"
    );
}

#[tokio::test]
async fn i8468_owner_refresh_scans_empty_owner_table_once_pg() {
    use crate::db::test_postgres_db::relation_scans;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    sqlx::query("ANALYZE intake_session_owners")
        .execute(&pool)
        .await
        .unwrap();
    let channels: Vec<u64> = (73368300..73368400).collect();
    let [before] = relation_scans(&pool, ["intake_session_owners"]).await;
    let snapshot = read_authority(&pool, "claude", &channels, "mac-a")
        .await
        .unwrap();
    assert_eq!(snapshot.len(), channels.len());
    assert!(snapshot.values().all(|row| row.owner.is_none()));
    let [after] = relation_scans(&pool, ["intake_session_owners"]).await;
    assert!(
        after - before <= 1,
        "empty authority must not scan once per channel"
    );

    sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status) VALUES ('claude',$1,'mac-a',0,'released'),('claude',$1,'mac-b',1,'active'),('codex',$2,'mac-b',1,'active')")
        .bind(channels[0].to_string())
        .bind(channels[1].to_string())
        .execute(&pool).await.unwrap();
    let snapshot = read_authority(&pool, "claude", &channels, "mac-a")
        .await
        .unwrap();
    let peer = &snapshot[&channels[0]];
    assert_eq!(peer.owner, Some(("mac-b".into(), 1)));
    assert!(!peer.managed);
    assert!(snapshot[&channels[1]].owner.is_none());
    assert!(snapshot[&channels[2]].owner.is_none());
    pool.close().await;
    db.drop().await;
}
