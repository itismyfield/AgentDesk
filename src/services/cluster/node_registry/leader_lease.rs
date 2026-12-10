use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::PgPool;

use super::{AdvisoryLockLease, CLUSTER_LEADER_ADVISORY_LOCK_ID};

const LEASE_LABEL: &str = "cluster-leader";

pub(super) struct LeaderLease {
    lease: Option<AdvisoryLockLease>,
    eligible: bool,
    active: Arc<AtomicBool>,
}

impl LeaderLease {
    pub(super) fn new(
        lease: Option<AdvisoryLockLease>,
        eligible: bool,
        active: Arc<AtomicBool>,
    ) -> Self {
        Self {
            lease,
            eligible,
            active,
        }
    }

    pub(super) fn active_flag(&self) -> Arc<AtomicBool> {
        self.active.clone()
    }

    pub(super) async fn on_heartbeat(&mut self, pool: &PgPool, instance_id: &str) {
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

        if self.lease.is_none() && self.eligible {
            match AdvisoryLockLease::try_acquire(pool, CLUSTER_LEADER_ADVISORY_LOCK_ID, LEASE_LABEL)
                .await
            {
                Ok(Some(lease)) => {
                    self.lease = Some(lease);
                    self.active.store(true, Ordering::Release);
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
}
