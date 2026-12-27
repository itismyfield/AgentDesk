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
    let health =
        pg_census::health_json(Some(&pool), crate::db::postgres::pressure_snapshot, || {
            crate::services::process_boot::initialize().id.as_str()
        });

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
