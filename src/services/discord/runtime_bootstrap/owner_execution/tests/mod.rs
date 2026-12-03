use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::tui_o::{channel_policy::BootChannels, ownership::GatewayOwnership};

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
