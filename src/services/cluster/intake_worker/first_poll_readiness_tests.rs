use crate::config::Config;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::cluster::intake_worker::{TickOutcome, run_intake_worker_tick};
use crate::services::cluster::{node_registry, readiness};

#[tokio::test(flavor = "current_thread")]
async fn first_worker_poll_publishes_readiness_for_peer_placement_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let worker = "boot-placement-node-b";
    let provider = "boot-placement";
    let _probe = readiness::ScopedExecutionProbe::install(&[(provider, true)]);
    let mut config = Config::default();
    config.cluster.instance_id = Some(worker.into());
    node_registry::register_boot_for_tests(&pool, &config, config.cluster.role)
        .await
        .unwrap();
    let peer_view = async || {
        let nodes = node_registry::list_worker_nodes(&pool, 60).await.unwrap();
        let node = nodes
            .into_iter()
            .find(|node| node["instance_id"] == worker)
            .unwrap();
        (
            !node["capabilities"]["execution_readiness"].is_null(),
            node["capabilities"]["intake_poller"]
                .get(provider)
                .is_some(),
        )
    };
    let before_first_poll = peer_view().await;
    let (_registry, shared) =
        crate::services::discord::health::owner_runtime_for_tests::registered("claude").await;
    let tick = run_intake_worker_tick(
        &pool,
        &shared,
        worker,
        provider,
        "boot-placement-owner",
        &|| false,
        crate::krx_services_tests::intake_worker_executor_tests::PORT,
    )
    .await;
    let after_first_poll = peer_view().await;
    pool.close().await;
    fixture.drop().await;
    assert_eq!(before_first_poll, (true, false));
    assert_eq!(tick.unwrap(), TickOutcome::QueueEmpty);
    assert_eq!(after_first_poll, (true, true));
}
