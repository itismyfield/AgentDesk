use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use sqlx::PgPool;

use super::{CLUSTER_LEADER_ADVISORY_LOCK_ID, LeaderLease};
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::postgres::AdvisoryLockLease;

const PREFERRED: &str = "preferred";
const BACKUP: &str = "backup";
const HEARTBEAT_SECS: u64 = 10;

fn no_workers() -> BoxFuture<'static, ()> {
    Box::pin(async {})
}

async fn try_leader_lock(pool: &PgPool) -> Option<AdvisoryLockLease> {
    AdvisoryLockLease::try_acquire(pool, CLUSTER_LEADER_ADVISORY_LOCK_ID, "cluster-leader-test")
        .await
        .expect("attempt cluster leader lock")
}

async fn lock_pid(pool: &PgPool, granted: bool) -> Option<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_locks
         WHERE locktype = 'advisory'
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
           AND classid = 0 AND objid = $1::bigint::oid AND objsubid = 1
           AND granted = $2",
    )
    .bind(CLUSTER_LEADER_ADVISORY_LOCK_ID)
    .bind(granted)
    .fetch_optional(pool)
    .await
    .expect("inspect cluster leader lock")
}

#[tokio::test]
async fn backup_acquires_on_first_heartbeat_after_preferred_loses_lease_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut preferred_lease = try_leader_lock(&pool).await.expect("preferred holds lease");
    let active = Arc::new(AtomicBool::new(false));
    let mut backup = LeaderLease::new(
        None,
        Some(PREFERRED),
        BACKUP,
        true,
        active.clone(),
        no_workers,
    );
    backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
    assert!(!active.load(Ordering::Acquire));

    let preferred_pid = lock_pid(&pool, true)
        .await
        .expect("preferred lease backend");
    let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 5000)")
        .bind(preferred_pid)
        .fetch_one(&pool)
        .await
        .expect("terminate preferred lease backend");
    assert!(terminated);
    assert!(preferred_lease.keepalive().await.is_err());

    backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
    assert!(active.load(Ordering::Acquire));
    assert!(try_leader_lock(&pool).await.is_none());

    drop(backup);
    drop(preferred_lease);
    pool.close().await;
    db.drop().await;
}

static FENCE_OBSERVATION: Mutex<Option<(PgPool, Arc<AtomicBool>)>> = Mutex::new(None);

fn observe_fenced_workers_before_unlock() -> BoxFuture<'static, ()> {
    let (pool, active) = FENCE_OBSERVATION
        .lock()
        .unwrap()
        .take()
        .expect("install handback observation");
    Box::pin(async move {
        assert!(!active.load(Ordering::Acquire));
        assert!(lock_pid(&pool, true).await.is_some());
        assert!(lock_pid(&pool, false).await.is_some());
    })
}

async fn publish_preferred_heartbeat(pool: &PgPool, age_ms: i64) {
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, process_id, last_heartbeat_at, started_at)
         VALUES ($1, $2, NOW() - ($3::bigint * INTERVAL '1 millisecond'),
                 NOW() - INTERVAL '1 minute')
         ON CONFLICT (instance_id) DO UPDATE
             SET last_heartbeat_at = EXCLUDED.last_heartbeat_at",
    )
    .bind(PREFERRED)
    .bind(std::process::id() as i32)
    .bind(age_ms)
    .execute(pool)
    .await
    .expect("write preferred heartbeat");
}

#[tokio::test]
async fn preferred_returns_after_two_advancing_heartbeats_and_backup_fences_first_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let backup_lease = try_leader_lock(&pool).await.expect("backup holds lease");
    let backup_active = Arc::new(AtomicBool::new(true));
    let mut backup = LeaderLease::new(
        Some(backup_lease),
        Some(PREFERRED),
        BACKUP,
        true,
        backup_active.clone(),
        observe_fenced_workers_before_unlock,
    );
    let preferred_active = Arc::new(AtomicBool::new(false));
    let preferred_task = tokio::spawn({
        let pool = pool.clone();
        let active = preferred_active.clone();
        async move {
            let mut preferred = LeaderLease::new(
                None,
                Some(PREFERRED),
                PREFERRED,
                true,
                active.clone(),
                no_workers,
            );
            let mut interval = tokio::time::interval(Duration::from_millis(10));
            while !active.load(Ordering::Acquire) {
                preferred
                    .wait_until_heartbeat(&pool, PREFERRED, &mut interval)
                    .await;
            }
            preferred
        }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while lock_pid(&pool, false).await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("preferred has queued for the leader lock");
    assert!(!preferred_active.load(Ordering::Acquire));

    *FENCE_OBSERVATION.lock().unwrap() = Some((pool.clone(), backup_active.clone()));
    publish_preferred_heartbeat(&pool, 1_500).await;
    backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
    assert!(backup_active.load(Ordering::Acquire), "one heartbeat");

    backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
    assert!(backup_active.load(Ordering::Acquire), "same heartbeat");

    publish_preferred_heartbeat(&pool, 750).await;
    backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
    assert!(backup_active.load(Ordering::Acquire), "streak restarted");

    publish_preferred_heartbeat(&pool, 0).await;
    backup.on_heartbeat(&pool, BACKUP, HEARTBEAT_SECS).await;
    assert!(!backup_active.load(Ordering::Acquire));
    assert!(FENCE_OBSERVATION.lock().unwrap().is_none());
    let preferred = tokio::time::timeout(Duration::from_secs(5), preferred_task)
        .await
        .expect("preferred wakes promptly after backup unlock")
        .expect("preferred lease task succeeds");
    assert!(preferred_active.load(Ordering::Acquire));
    assert!(try_leader_lock(&pool).await.is_none());

    drop(preferred);
    drop(backup);
    pool.close().await;
    db.drop().await;
}
