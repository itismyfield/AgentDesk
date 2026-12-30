use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::session_host::idle_cleanup::HostedIdleGuard;
use crate::services::session_host::operation_policy::HOSTED_IDLE_POLICY;
use adk_runtime::services::tui_o::writer::host::no_debt;
use sqlx::PgPool;

pub(super) async fn current<F: Future<Output = bool>>(
    pool: &PgPool,
    record: &HostedExecution,
    (key, guard): (&str, &HostedIdleGuard),
    stage: &'static str,
    unoccupied: impl FnOnce() -> F,
) -> Result<(), String> {
    if guard.finished_routine() {
        let channel = guard
            .channel_id()
            .parse()
            .map_err(|_| "invalid idle channel")?;
        let (remaining, _) = no_debt(channel, &[]).await?;
        if remaining != Some(0) {
            return Err(format!("writer_unsettled_{stage}"));
        }
    }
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
    ended: bool,
    unoccupied: impl Fn() -> F,
) -> Result<(), String> {
    current(pool, record, idle, "under_fence", &unoccupied).await?;
    if ended {
        return Ok(());
    }
    let guard = idle.1.clone();
    tokio::task::spawn_blocking(move || guard.prove_before_close())
        .await
        .map_err(|_| "idle_proof_worker_failed")?
        .map_err(|why| why.as_str())?;
    current(pool, record, idle, "after_proof", unoccupied).await
}
