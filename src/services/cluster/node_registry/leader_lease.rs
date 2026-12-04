use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use sqlx::PgPool;
use tokio::time::Interval;

use super::{AdvisoryLockLease, CLUSTER_LEADER_ADVISORY_LOCK_ID};

const LEASE_LABEL: &str = "cluster-leader";

type PreferredWait = BoxFuture<'static, Result<AdvisoryLockLease, String>>;

pub(super) struct LeaderLease {
    lease: Option<AdvisoryLockLease>,
    preference: Option<PreferredLeader>,
    eligible: bool,
    active: Arc<AtomicBool>,
    wait_for_leader_workers: fn() -> BoxFuture<'static, ()>,
}

enum PreferredLeader {
    Local {
        application_name: String,
        waiting: Option<PreferredWait>,
    },
    Peer {
        instance_id: String,
        application_prefix: String,
        heartbeats: Heartbeats,
    },
}

#[derive(Default)]
struct Heartbeats {
    last_sample: Option<HeartbeatSample>,
    advanced: bool,
}

#[derive(Clone, Copy, sqlx::FromRow)]
struct HeartbeatSample {
    started_at: DateTime<Utc>,
    last_heartbeat_at: DateTime<Utc>,
}

impl Heartbeats {
    fn observe(&mut self, sample: Option<HeartbeatSample>) -> bool {
        let previous = self.last_sample;
        let advanced = sample.is_some_and(|sample| {
            previous.is_none_or(|previous| {
                sample.started_at != previous.started_at
                    || sample.last_heartbeat_at > previous.last_heartbeat_at
            })
        });
        let recovered = self.advanced
            && advanced
            && previous
                .zip(sample)
                .is_some_and(|(old, new)| old.started_at == new.started_at);
        self.advanced = advanced;
        if advanced {
            self.last_sample = sample;
        }
        recovered
    }
}

impl LeaderLease {
    pub(super) fn new(
        lease: Option<AdvisoryLockLease>,
        preferred_leader: Option<&str>,
        instance_id: &str,
        eligible: bool,
        active: Arc<AtomicBool>,
        wait_for_leader_workers: fn() -> BoxFuture<'static, ()>,
    ) -> Self {
        let preference = preferred_leader
            .map(str::trim)
            .filter(|preferred| eligible && !preferred.is_empty())
            .map(|preferred| {
                let application_prefix = preferred_application_prefix(preferred);
                if preferred == instance_id {
                    PreferredLeader::Local {
                        application_name: format!("{application_prefix}{}", std::process::id()),
                        waiting: None,
                    }
                } else {
                    PreferredLeader::Peer {
                        instance_id: preferred.to_owned(),
                        application_prefix,
                        heartbeats: Heartbeats::default(),
                    }
                }
            });
        Self {
            lease,
            preference,
            eligible,
            active,
            wait_for_leader_workers,
        }
    }

    pub(super) async fn wait_until_heartbeat(
        &mut self,
        pool: &PgPool,
        instance_id: &str,
        interval: &mut Interval,
    ) {
        if self.lease.is_none()
            && let Some(PreferredLeader::Local {
                application_name,
                waiting,
            }) = &mut self.preference
        {
            // Keep the same queued request alive while heartbeats are published.
            let request = waiting.get_or_insert_with(|| {
                let pool = pool.clone();
                let application_name = application_name.clone();
                Box::pin(async move {
                    AdvisoryLockLease::acquire_waiting(
                        &pool,
                        CLUSTER_LEADER_ADVISORY_LOCK_ID,
                        LEASE_LABEL,
                        &application_name,
                    )
                    .await
                })
            });
            let result = tokio::select! {
                _ = interval.tick() => return,
                result = request => result,
            };
            *waiting = None;
            match result {
                Ok(lease) => {
                    self.activate(lease);
                    tracing::info!(
                        instance_id,
                        "[cluster] preferred node acquired leader advisory lock"
                    );
                }
                Err(error) => {
                    tracing::warn!("[cluster] preferred leader lease retry failed: {error}")
                }
            }
        }
        interval.tick().await;
    }

    pub(super) async fn on_heartbeat(
        &mut self,
        pool: &PgPool,
        instance_id: &str,
        interval_secs: u64,
    ) {
        if let Some(lease) = self.lease.as_mut()
            && let Err(error) = lease.keepalive().await
        {
            tracing::warn!("[cluster] leader lease keepalive failed: {error}");
            // Lease loss is the only involuntary leader_active -> false flip: one record per self-fence
            // (a voluntary yield to the preferred node is not a fence).
            crate::services::observability::record_cluster_event(
                "self_fence",
                "cluster_leader",
                Some("lease_keepalive_failed"),
                serde_json::json!({"instance_id": instance_id}),
            );
            self.active.store(false, Ordering::Release);
            self.lease = None;
        }

        if self.lease.is_some() {
            self.yield_to_preferred(pool, instance_id, interval_secs)
                .await;
        } else if self.eligible && !matches!(self.preference, Some(PreferredLeader::Local { .. })) {
            if let Some(PreferredLeader::Peer { heartbeats, .. }) = &mut self.preference {
                *heartbeats = Heartbeats::default();
            }
            match AdvisoryLockLease::try_acquire(pool, CLUSTER_LEADER_ADVISORY_LOCK_ID, LEASE_LABEL)
                .await
            {
                Ok(Some(lease)) => {
                    self.activate(lease);
                    tracing::info!(
                        instance_id,
                        "[cluster] acquired leader advisory lock via failover"
                    );
                }
                Ok(None) => {}
                Err(error) => tracing::warn!("[cluster] leader lease retry failed: {error}"),
            }
        }
    }

    fn activate(&mut self, lease: AdvisoryLockLease) {
        self.lease = Some(lease);
        self.active.store(true, Ordering::Release);
    }

    async fn yield_to_preferred(&mut self, pool: &PgPool, instance_id: &str, interval_secs: u64) {
        let Some(PreferredLeader::Peer {
            instance_id: preferred,
            application_prefix,
            heartbeats,
        }) = &mut self.preference
        else {
            return;
        };
        let sample = preferred_heartbeat(pool, preferred, application_prefix, interval_secs)
            .await
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "[cluster] preferred leader heartbeat lookup failed");
                None
            });
        if heartbeats.observe(sample)
            && let Some(lease) = self.lease.take()
        {
            self.active.store(false, Ordering::Release);
            (self.wait_for_leader_workers)().await;
            match lease.unlock().await {
                Ok(()) => tracing::info!(
                    instance_id,
                    preferred,
                    "[cluster] yielded leader advisory lock to preferred node"
                ),
                Err(error) => tracing::warn!("[cluster] leader lease unlock failed: {error}"),
            }
        }
    }
}

fn preferred_application_prefix(instance_id: &str) -> String {
    let tag = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, instance_id.as_bytes());
    format!("cluster-leader:{}:", tag.simple())
}

async fn preferred_heartbeat(
    pool: &PgPool,
    instance_id: &str,
    application_prefix: &str,
    interval_secs: u64,
) -> Result<Option<HeartbeatSample>, sqlx::Error> {
    // A waiting lock for this boot proves that the preferred node can take over.
    sqlx::query_as(
        "SELECT n.started_at, n.last_heartbeat_at
           FROM worker_nodes n
          WHERE n.instance_id = $1 AND n.status = 'online'
            AND n.last_heartbeat_at >= NOW() - ($3::BIGINT * INTERVAL '1 second')
            AND EXISTS (
                 SELECT 1 FROM pg_locks l
                   JOIN pg_stat_activity a ON a.pid = l.pid
                  WHERE a.datname = current_database()
                    AND a.application_name = $2 || n.process_id::text
                    AND l.locktype = 'advisory' AND NOT l.granted
                    AND l.classid = 0 AND l.objid = $4::BIGINT::OID AND l.objsubid = 1
            )",
    )
    .bind(instance_id)
    .bind(application_prefix)
    .bind(interval_secs as i64)
    .bind(CLUSTER_LEADER_ADVISORY_LOCK_ID)
    .fetch_optional(pool)
    .await
}

#[cfg(test)]
mod tests {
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
}
