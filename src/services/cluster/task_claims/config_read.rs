//! A claim captures the validated cluster snapshot before starting SQL.

use sqlx::PgPool;

use super::{TaskDispatchClaimOutcome, TaskDispatchClaimRequest};

#[cfg(all(test, unix))]
#[path = "config_read_tests.rs"]
mod config_read_tests;

pub async fn claim_task_dispatches(
    pool: &PgPool,
    request: &TaskDispatchClaimRequest,
) -> Result<TaskDispatchClaimOutcome, String> {
    let cluster_config = std::panic::catch_unwind(|| {
        crate::config::snapshot()
            .map(|config| config.cluster.clone())
            .unwrap_or_default()
    })
    .map_err(|_| "read cluster config for task dispatch claims: panic".to_string())?;
    super::claim::claim_task_dispatches_with_cluster_config(pool, request, &cluster_config).await
}
