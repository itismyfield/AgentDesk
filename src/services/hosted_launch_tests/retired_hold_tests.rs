use super::*;
use crate::services::hosted_launch::retired_durability_tests::{SyncFault, hold_path};

#[tokio::test(flavor = "multi_thread")]
async fn retired_launch_requires_absent_n1_hold_durability_before_n2_create_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let n1 = record(&owner(CHANNEL), "retired-n1", HostedState::Retired);
    let raw = Some(wire(&n1));
    seed_row(&pool, raw.clone()).await;
    let path = hold_path(&n1.execution_nonce);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let fault = SyncFault::new(&path);
    fault.fail(true);
    let host = core();
    let prepared = Arc::new(AtomicUsize::new(0));
    let count = prepared.clone();
    let result = start_session(
        &pool,
        launch(Some(endpoint(&host))),
        move |incarnation| {
            count.fetch_add(1, Ordering::SeqCst);
            command(incarnation)
        },
        None,
    )
    .await;
    assert_eq!(
        host.world().sessions.len(),
        0,
        "N2 create must wait for durable N1 hold absence: {result:?}"
    );
    assert!(
        matches!(&result, Err(HostedLaunchError::RetiredHold(_))),
        "durability failure must keep its RetiredHold classification: {result:?}"
    );
    assert_eq!(prepared.load(Ordering::SeqCst), 0);
    assert_eq!(stored(&pool).await, raw);
    assert_eq!(
        fault.calls(),
        1,
        "the production launch must reach the fsync seam"
    );
    fault.fail(false);
    let result = start_session(&pool, launch(Some(endpoint(&host))), command, None)
        .await
        .unwrap();
    let HostedLaunchOutcome::Launched {
        execution_nonce, ..
    } = result
    else {
        panic!("{result:?}")
    };
    assert_ne!(execution_nonce, n1.execution_nonce);
    assert_eq!(fault.calls(), 2);
    assert_eq!(host.world().sessions.len(), 1);
    let HostedRecord::Known(n2) = decoded(stored(&pool).await) else {
        panic!("N2 missing")
    };
    assert_eq!(n2.state, HostedState::Pending);
    assert_eq!(n2.execution_nonce, execution_nonce);
    assert_eq!(n2.location.unwrap().pane_id, "t0");
    assert!(matches!(
        start_session(&pool, launch(Some(endpoint(&host))), command, None).await,
        Err(HostedLaunchError::Occupied(Some(HostedState::Pending)))
    ));
    assert_eq!(host.world().sessions.len(), 1);
    assert_eq!(fault.calls(), 2);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retired_launch_normal_fresh_once_and_live_rows_untouched_pg() {
    use crate::config::session_hosts::{force_config_for_test, local_node};
    use crate::db::dispatched_sessions::hosted_execution::{LIVE, list_local_rows_pg};
    use crate::domain::provider::ProviderKind::Claude;
    use crate::services::session_host::registry::session_core_rig_tests::boot_config;
    use crate::services::turn_host::expected_owner;

    let root = crate::config::TestRuntimeRootGuard::new();
    for state in [
        HostedState::Bound,
        HostedState::Pending,
        HostedState::Retired,
    ] {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut old = owner(CHANNEL);
        old.runtime_root = root.path().display().to_string();
        let n1 = record(&old, "normal-n1", state);
        let raw = Some(wire(&n1));
        seed_row(&pool, raw.clone()).await;
        let path = hold_path(&n1.execution_nonce);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "hold unchanged for live rows").unwrap();
        let fault = SyncFault::new(&path);
        let host = core();
        let mut config = boot_config(
            (&old.owner_node, CHANNEL, &Claude),
            HostKind::HerdrCore,
            &[&host],
        );
        config.cluster.enabled = false;
        let _boot = force_config_for_test(&config);
        if state == HostedState::Bound {
            let node = local_node().unwrap();
            assert_eq!(
                list_local_rows_pg(&pool, &node, LIVE).await.unwrap().len(),
                1
            );
            config.cluster.enabled = true;
            let _joined = force_config_for_test(&config);
            assert_eq!(local_node(), Some(node));
        }
        let mut request = launch(Some(endpoint(&host)));
        request.owner =
            expected_owner(&Claude, CHANNEL.parse().unwrap(), Some(SESSION_KEY)).unwrap();
        let result = start_session(&pool, request, command, None).await;
        if state == HostedState::Retired {
            assert!(
                matches!(result, Ok(HostedLaunchOutcome::Launched { .. })),
                "{result:?}"
            );
            assert_eq!(host.world().sessions.len(), 1);
            assert_eq!(fault.calls(), 1);
            assert!(!path.exists());
        } else {
            assert_eq!(result, Err(HostedLaunchError::Occupied(Some(state))));
            assert_eq!(host.world().sessions.len(), 0);
            assert_eq!(stored(&pool).await, raw);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "hold unchanged for live rows"
            );
            assert_eq!(fault.calls(), 0);
        }
        pool.close().await;
        db.drop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn retired_launch_owner_mismatch_keeps_n1_hold_and_row_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut other = owner(CHANNEL);
    other.runtime_root = "/another-runtime".into();
    let n1 = record(&other, "other-owner-n1", HostedState::Retired);
    let raw = Some(wire(&n1));
    seed_row(&pool, raw.clone()).await;
    let path = hold_path(&n1.execution_nonce);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "other owner hold").unwrap();
    let fault = SyncFault::new(&path);
    let host = core();
    let result = start_session(&pool, launch(Some(endpoint(&host))), command, None).await;
    assert_eq!(
        result,
        Err(HostedLaunchError::RetiredHold(
            "retired owner differs: runtime_root".into()
        ))
    );
    assert_eq!(host.world().sessions.len(), 0);
    assert_eq!(stored(&pool).await, raw);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "other owner hold");
    assert_eq!(fault.calls(), 0);
    pool.close().await;
    db.drop().await;
}
