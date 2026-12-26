use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::session_host::HerdrTarget;
use crate::services::session_host::herdr_host::HostedIdleGuard;
use crate::services::session_host::operation_policy::HOSTED_IDLE_POLICY;
use sqlx::PgPool;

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
    target: Option<&HerdrTarget>,
    ended: bool,
    unoccupied: impl Fn() -> F,
) -> Result<(), String> {
    current(pool, record, idle, "under_fence", &unoccupied).await?;
    if ended {
        return Ok(());
    }
    let (target, guard) = (target.cloned(), idle.1.clone());
    tokio::task::spawn_blocking(move || guard.prove_before_close(target.as_ref()))
        .await
        .map_err(|_| "idle_proof_worker_failed")?
        .map_err(|why| why.as_str())?;
    current(pool, record, idle, "after_proof", unoccupied).await
}
