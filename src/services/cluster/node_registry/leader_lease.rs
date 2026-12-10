use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use sqlx::PgPool;
use tokio::time::Interval;

use super::{AdvisoryLockLease, CLUSTER_LEADER_ADVISORY_LOCK_ID};

const LEASE_LABEL: &str = "cluster-leader";

type PreferredWait = BoxFuture<'static, Result<AdvisoryLockLease, String>>;

pub(super) struct LeaderLease<F = fn() -> BoxFuture<'static, ()>> {
    lease: Option<AdvisoryLockLease>,
    preference: Option<PreferredLeader>,
    eligible: bool,
    active: Arc<AtomicBool>,
    wait_for_leader_workers: F,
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
    has_fresh_sample: bool,
}

#[derive(sqlx::FromRow)]
struct HeartbeatSample {
    started_at: DateTime<Utc>,
    last_heartbeat_at: DateTime<Utc>,
    valid_for_secs: f64,
    heartbeat_streak_since: Option<String>,
}

impl Heartbeats {
    fn observe(&mut self, sample: Option<HeartbeatSample>) -> bool {
        let Some(sample) = sample else {
            self.has_fresh_sample = false;
            return false;
        };
        let mut recovered = false;
        if let Some(previous) = self.last_sample.as_ref()
            && sample.started_at == previous.started_at
        {
            if sample.last_heartbeat_at <= previous.last_heartbeat_at {
                self.has_fresh_sample &= sample.last_heartbeat_at == previous.last_heartbeat_at;
                return false;
            }
            recovered = self.has_fresh_sample
                && match (
                    &previous.heartbeat_streak_since,
                    &sample.heartbeat_streak_since,
                ) {
                    (Some(old), Some(new)) => old == new,
                    _ => {
                        (sample.last_heartbeat_at - previous.last_heartbeat_at).as_seconds_f64()
                            <= previous.valid_for_secs
                    }
                };
        }
        self.last_sample = Some(sample);
        self.has_fresh_sample = true;
        recovered
    }
}

impl<F: Fn() -> BoxFuture<'static, ()>> LeaderLease<F> {
    pub(super) fn new(
        lease: Option<AdvisoryLockLease>,
        preferred_leader: Option<&str>,
        instance_id: &str,
        eligible: bool,
        active: Arc<AtomicBool>,
        wait_for_leader_workers: F,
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

    pub(super) fn active_flag(&self) -> Arc<AtomicBool> {
        self.active.clone()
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
        r#"SELECT n.started_at, n.last_heartbeat_at, freshness.valid_for_secs,
                  n.capabilities->>'heartbeat_streak_since' AS heartbeat_streak_since
           FROM worker_nodes n
           CROSS JOIN LATERAL (
               SELECT GREATEST(1, COALESCE(2 * jsonb_path_query_first(n.capabilities,
                   '$.cluster_heartbeat_interval_secs ? (@.type() == "number")')::DOUBLE PRECISION,
                   $3::BIGINT)) AS valid_for_secs
           ) freshness
          WHERE n.instance_id = $1 AND n.status = 'online'
            AND EXTRACT(EPOCH FROM (NOW() - n.last_heartbeat_at)) <= freshness.valid_for_secs
            AND EXISTS (
                 SELECT 1 FROM pg_locks l
                   JOIN pg_stat_activity a ON a.pid = l.pid
                  WHERE a.datname = current_database()
                    AND a.application_name = $2 || n.process_id::text
                    AND l.locktype = 'advisory' AND NOT l.granted
                    AND l.classid = 0 AND l.objid = $4::BIGINT::OID AND l.objsubid = 1
            )"#,
    )
    .bind(instance_id)
    .bind(application_prefix)
    .bind(interval_secs as i64)
    .bind(CLUSTER_LEADER_ADVISORY_LOCK_ID)
    .fetch_optional(pool)
    .await
}
