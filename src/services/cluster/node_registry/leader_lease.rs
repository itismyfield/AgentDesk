use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sqlx::PgPool;

use super::{AdvisoryLockLease, CLUSTER_LEADER_ADVISORY_LOCK_ID};

const LEASE_LABEL: &str = "cluster-leader";

#[derive(Clone, Copy, Debug)]
struct Grant {
    epoch: u64,
    deadline: Option<Instant>,
}

impl From<&AdvisoryLockLease> for Grant {
    fn from(lease: &AdvisoryLockLease) -> Self {
        Self {
            epoch: lease.epoch(),
            deadline: lease.deadline(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(in crate::services::cluster) struct LeaderAuthority {
    grant: Arc<Mutex<Option<Grant>>>,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) test_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl LeaderAuthority {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn for_test(test_flag: Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self {
            test_flag: Some(test_flag),
            ..Self::default()
        }
    }

    pub(in crate::services::cluster) fn epoch(&self) -> Option<u64> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(flag) = &self.test_flag {
            return flag.load(std::sync::atomic::Ordering::Acquire).then_some(0);
        }
        self.grant
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|grant| {
                grant
                    .deadline
                    .is_none_or(|deadline| Instant::now() < deadline)
            })
            .map(|grant| grant.epoch)
    }

    fn publish(&self, lease: &AdvisoryLockLease) {
        *self.grant.lock().unwrap_or_else(PoisonError::into_inner) = Some(Grant::from(lease));
    }

    fn clear(&self, epoch: u64) {
        let mut grant = self.grant.lock().unwrap_or_else(PoisonError::into_inner);
        if grant.as_ref().is_some_and(|grant| grant.epoch == epoch) {
            *grant = None;
        }
    }
}

pub(super) struct LeaderLease {
    lease: Option<AdvisoryLockLease>,
    eligible: bool,
    ttl: Duration,
    authority: LeaderAuthority,
}

impl LeaderLease {
    pub(super) fn new(lease: Option<AdvisoryLockLease>, eligible: bool, ttl: Duration) -> Self {
        let authority = LeaderAuthority::default();
        if let Some(lease) = &lease {
            authority.publish(lease);
        }
        Self {
            lease,
            eligible,
            ttl,
            authority,
        }
    }

    pub(super) async fn acquire(
        pool: &PgPool,
        ttl: Duration,
    ) -> Result<Option<AdvisoryLockLease>, String> {
        AdvisoryLockLease::try_acquire_expiring(
            pool,
            CLUSTER_LEADER_ADVISORY_LOCK_ID,
            LEASE_LABEL,
            ttl,
        )
        .await
    }

    pub(super) fn authority(&self) -> LeaderAuthority {
        self.authority.clone()
    }

    pub(super) async fn on_heartbeat(&mut self, pool: &PgPool, instance_id: &str) {
        if let Some(lease) = self.lease.as_mut() {
            let epoch = lease.epoch();
            let result = if self.authority.epoch() == Some(epoch) {
                lease.keepalive().await
            } else {
                Err("leader heartbeat expired".to_owned())
            };
            if result.is_ok() && self.authority.epoch() == Some(epoch) {
                self.authority.publish(lease);
                return;
            }
            tracing::warn!(?result, epoch, "[cluster] leader lease keepalive lost");
            crate::services::observability::record_cluster_event(
                "self_fence",
                "cluster_leader",
                Some("lease_keepalive_failed"),
                serde_json::json!({"instance_id": instance_id}),
            );
            self.authority.clear(epoch);
            self.lease = None;
        }

        if self.eligible {
            match Self::acquire(pool, self.ttl).await {
                Ok(Some(lease)) => {
                    self.authority.publish(&lease);
                    tracing::info!(
                        instance_id,
                        epoch = lease.epoch(),
                        "[cluster] acquired leader advisory lock via failover"
                    );
                    self.lease = Some(lease);
                }
                Ok(None) => {}
                Err(error) => tracing::warn!("[cluster] leader lease retry failed: {error}"),
            }
        }
    }
}

impl Drop for LeaderLease {
    fn drop(&mut self) {
        if let Some(lease) = &self.lease {
            self.authority.clear(lease.epoch());
        }
    }
}
