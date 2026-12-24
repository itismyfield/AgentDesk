use crate::config::session_hosts::{idle_cleanup_threshold, local_node};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::session_host::HerdrTarget;
use crate::services::session_host::herdr_host::{HostedIdleGuard, HostedIdlePolicy};
use crate::services::session_host::operation_policy::terminate_enabled;
use sqlx::PgPool;

const HOSTED_IDLE_POLICY: HostedIdlePolicy = HostedIdlePolicy {
    local_owner_enabled: |node| terminate_enabled() && local_node().as_deref() == Some(node),
    minimum_idle_minutes: || idle_cleanup_threshold().minutes(),
};

pub(super) async fn current<F: Future<Output = bool>>(
    pool: &PgPool,
    record: &HostedExecution,
    (key, guard): (&str, &HostedIdleGuard),
    stage: &'static str,
    unoccupied: impl FnOnce() -> F,
) -> Result<(), String> {
    if !guard.current(pool, key, record, HOSTED_IDLE_POLICY).await {
        return Err(format!("guard_not_current_{stage}"));
    }
    if !unoccupied().await {
        return Err(format!("unoccupied_unverified_{stage}"));
    }
    Ok(())
}

pub(super) async fn before_close<F: Future<Output = bool>>(
    pool: &PgPool,
    record: &HostedExecution,
    idle: (&str, &HostedIdleGuard),
    target: &HerdrTarget,
    ended: bool,
    unoccupied: impl Fn() -> F,
) -> Result<(), String> {
    current(pool, record, idle, "under_fence", &unoccupied).await?;
    if ended {
        return Ok(());
    }
    let (target, read, minutes) = (target.clone(), record.clone(), idle.1.minutes());
    tokio::task::spawn_blocking(move || target.idle_cleanup_proven(&read, minutes))
        .await
        .map_err(|_| "idle_proof_worker_failed")?
        .map_err(|why| why.as_str())?;
    current(pool, record, idle, "after_proof", unoccupied).await
}
