use super::*;
use crate::db::postgres::AdvisoryLockLease;
use crate::services::discord::runtime_bootstrap::gateway_lease_recovery::gateway_lease_application_name_for;
use std::sync::atomic::{AtomicBool, AtomicUsize};

const TOKEN: &str = "discord_7465737467617465";
const HOME_PID: u32 = 4242;

async fn advertise_home(pool: &sqlx::PgPool, grace_secs: u64) -> Arc<SharedData> {
    let mut config = crate::config::Config::default();
    config.data.dir = crate::config::runtime_root().unwrap().join("data");
    config.cluster.enabled = true;
    config.cluster.instance_id = Some("backup".into());
    config.cluster.gateway_preferred_instance_id = Some("home".into());
    config.cluster.gateway_yield_grace_secs = grace_secs;
    crate::config_live_reload::install(config);
    sqlx::query(
        "INSERT INTO worker_nodes(instance_id, process_id, status, last_heartbeat_at, capabilities)
                 VALUES ('home', $1, 'online', NOW(), $2)",
    )
    .bind(HOME_PID as i32)
    .bind(json!({"discord_gateway": {"waiting_providers": ["claude"]}}))
    .execute(pool)
    .await
    .unwrap();
    crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()))
}

async fn hold(pool: &sqlx::PgPool, token: &str, node: &str, pid: u32) -> AdvisoryLockLease {
    AdvisoryLockLease::try_acquire_named_expiring(
        pool,
        discord_gateway_lock_id(token),
        "preferred holder test",
        gateway_lease_application_name_for(node, pid, "claude"),
        None,
    )
    .await
    .unwrap()
    .unwrap()
}

async fn start_backup(shared: &Arc<SharedData>) -> GatewayLeaseOutcome {
    run_bot_acquire_gateway_lease(
        shared,
        TOKEN,
        &ProviderKind::Claude,
        &Arc::new(AtomicUsize::new(0)),
        &Arc::new(AtomicBool::new(true)),
        &Arc::new(health::HealthRegistry::new()),
        0,
        &mut GatewayHandbackBreaker::for_owner("claude", TOKEN),
    )
    .await
}

#[tokio::test]
async fn preferred_holder_at_boot_enters_standby_before_first_poll_pg() {
    let (_root, _live, _paths) = snapshot_root();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared = advertise_home(&pool, 90).await;
    let held = hold(&pool, TOKEN, "home", HOME_PID).await;
    let (_capture, reader) = observability_capture();
    let outcome = tokio::time::timeout(Duration::from_secs(3), start_backup(&shared)).await;
    held.unlock().await.unwrap();
    pool.close().await;
    fixture.drop().await;
    assert!(
        matches!(outcome, Ok(GatewayLeaseOutcome::Standby)),
        "confirmed preferred holder must settle before the first 5s poll"
    );
    let view = shared.restart.gateway_lease_diagnostics.projection();
    assert_eq!(view.last_result, Some(LeaseResult::Held));
    assert!(!view.results.contains_key(&LeaseResult::Waiting));
    assert!(!observability_logs(reader).contains("still waiting after"));
}

#[tokio::test]
async fn preferred_holder_taking_lease_during_grace_ends_wait_pg() {
    let (_root, _live, _paths) = snapshot_root();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared = advertise_home(&pool, 90).await;
    let (_capture, reader) = observability_capture();
    let mut starting = Box::pin(start_backup(&shared));
    let waiting = async {
        while shared
            .restart
            .gateway_lease_diagnostics
            .projection()
            .last_result
            != Some(LeaseResult::RefusedWhileFree)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        _ = &mut starting => panic!("a genuine preferred waiter must receive its grace"),
        result = tokio::time::timeout(Duration::from_secs(3), waiting) => result.expect("backup observed the free lock"),
    }
    let held = hold(&pool, TOKEN, "home", HOME_PID).await;
    let outcome = tokio::time::timeout(Duration::from_secs(8), starting).await;
    held.unlock().await.unwrap();
    pool.close().await;
    fixture.drop().await;
    assert!(
        matches!(outcome, Ok(GatewayLeaseOutcome::Standby)),
        "first poll after the grant must end the grace"
    );
    assert!(!observability_logs(reader).contains("still waiting after"));
}

#[tokio::test]
async fn preferred_holder_must_match_key_and_current_process_pg() {
    let (_root, _live, _paths) = snapshot_root();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared = advertise_home(&pool, 1).await;
    let other_key = hold(&pool, "discord_000000000000ffff", "home", HOME_PID).await;
    let stale = hold(&pool, TOKEN, "home", HOME_PID - 1).await;
    let (_capture, reader) = observability_capture();
    let started = tokio::time::Instant::now();
    let outcome = start_backup(&shared).await;
    let elapsed = started.elapsed();
    stale.unlock().await.unwrap();
    other_key.unlock().await.unwrap();
    pool.close().await;
    fixture.drop().await;
    assert!(matches!(outcome, GatewayLeaseOutcome::Standby));
    assert!(
        elapsed >= Duration::from_secs(1),
        "the current preferred process is still waiting"
    );
    assert!(observability_logs(reader).contains("still waiting after 1s"));
}

#[tokio::test]
async fn preferred_holder_error_keeps_yielding_pg() {
    let (_root, _live, _paths) = snapshot_root();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared = advertise_home(&pool, 1).await;
    sqlx::query("UPDATE worker_nodes SET process_id = NULL WHERE instance_id = 'home'")
        .execute(&pool)
        .await
        .unwrap();
    let held = hold(&pool, TOKEN, "home", HOME_PID).await;
    let (_capture, reader) = observability_capture();
    let outcome = tokio::time::timeout(Duration::from_secs(8), start_backup(&shared)).await;
    held.unlock().await.unwrap();
    pool.close().await;
    fixture.drop().await;

    assert!(matches!(outcome, Ok(GatewayLeaseOutcome::Standby)));
    assert!(
        shared
            .restart
            .gateway_lease_diagnostics
            .projection()
            .results
            .contains_key(&LeaseResult::Waiting)
    );
    let logs = observability_logs(reader);
    assert!(logs.contains("grace expired with unknown holder"));
    assert!(logs.contains("no registered process ID for home"));
}

#[tokio::test]
async fn stalled_preferred_holder_lookup_allows_restart_pg() {
    use sqlx::Connection;

    let (root, _live, _paths) = snapshot_root();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    // Only the holder query reads mode. Diagnostics can still read the lock snapshot.
    sqlx::raw_sql(
        "CREATE SCHEMA holder_timeout;
         CREATE FUNCTION holder_timeout.wait_for_holder(mode text) RETURNS text
             LANGUAGE plpgsql STABLE AS $$
         BEGIN
             PERFORM pg_advisory_xact_lock(914802700);
             RETURN mode;
         END
         $$;
         CREATE VIEW holder_timeout.pg_locks AS
         SELECT l.locktype, l.granted, l.database, l.classid, l.objid, l.objsubid, l.pid,
                holder_timeout.wait_for_holder(l.mode) AS mode
           FROM pg_catalog.pg_locks l",
    )
    .execute(&pool)
    .await
    .unwrap();
    let startup_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|connection, _| {
            Box::pin(async move {
                sqlx::query("SET search_path = holder_timeout, public, pg_catalog")
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect_with(
            (*pool.connect_options())
                .clone()
                .application_name("preferred-holder-timeout-test"),
        )
        .await
        .unwrap();
    let shared = advertise_home(&startup_pool, 90).await;
    let held = hold(&pool, TOKEN, "home", HOME_PID).await;
    let mut blocker = sqlx::PgConnection::connect_with(&pool.connect_options())
        .await
        .unwrap();
    let mut barrier = blocker.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(914802700)")
        .execute(&mut *barrier)
        .await
        .unwrap();
    let publish_restart = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                             WHERE application_name = 'preferred-holder-timeout-test'
                               AND wait_event = 'advisory')",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        create_gateway_self_fence_restart_request(
            root.path(),
            &ProviderKind::Claude,
            "test-restart",
        )
    };
    let started = tokio::time::Instant::now();
    let (outcome, marker) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(4), start_backup(&shared)),
        tokio::time::timeout(Duration::from_secs(2), publish_restart),
    );
    let elapsed = started.elapsed();
    barrier.rollback().await.unwrap();
    blocker.close().await.unwrap();
    held.unlock().await.unwrap();
    startup_pool.close().await;
    pool.close().await;
    fixture.drop().await;

    assert_eq!(
        marker,
        Ok(Ok(true)),
        "publish while the holder query is blocked"
    );
    assert!(
        matches!(outcome, Ok(GatewayLeaseOutcome::Standby)),
        "a blocked holder query must time out so startup can see the restart request"
    );
    assert!(elapsed >= Duration::from_secs(2));
    assert_eq!(
        shared.restart.gateway_lease_diagnostics.projection().tries,
        0
    );
}
