//! A claim captures the validated cluster snapshot before starting SQL.

use sqlx::PgPool;

use super::{TaskDispatchClaimOutcome, TaskDispatchClaimRequest};
use crate::config::ClusterConfig;

#[cfg(all(test, unix))]
#[path = "config_read_tests.rs"]
mod config_read_tests;

pub async fn claim_task_dispatches(
    pool: &PgPool,
    request: &TaskDispatchClaimRequest,
) -> Result<TaskDispatchClaimOutcome, String> {
    claim_after_reading(pool, request, || {
        crate::config::snapshot()
            .map(|config| config.cluster.clone())
            .unwrap_or_default()
    })
    .await
}

/// Claims only after `read` finished on a blocking thread; a read that panicked or was cancelled
/// fails the claim rather than claiming with defaults.
macro_rules! __adk_probe_item_26_1 {
    ($__vis0:vis) => {
$__vis0 async fn claim_after_reading(
    pool: &PgPool,
    request: &TaskDispatchClaimRequest,
    read: impl FnOnce() -> ClusterConfig + Send + 'static,
) -> Result<TaskDispatchClaimOutcome, String> {
    let cluster_config = tokio::task::spawn_blocking(read)
        .await
        .map_err(|error| format!("read cluster config for task dispatch claims: {error}"))?;
    super::claim_task_dispatches_with_cluster_config(pool, request, &cluster_config).await
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_26_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_26_1!(pub);
