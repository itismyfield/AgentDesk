use super::{
    HerdrTarget, HostedExecution, HostedIdleGuard, PgPool, TerminationResult,
    TerminationResult::Refused, local_node, terminate_enabled,
};
use crate::config::session_hosts::idle_cleanup_threshold;
use crate::services::session_host::herdr_host::HostedIdlePolicy;

pub(super) async fn current<F: Future<Output = bool>>(
    pool: &PgPool,
    record: &HostedExecution,
    (key, guard): (&str, &HostedIdleGuard),
    stage: &'static str,
    unoccupied: impl FnOnce() -> F,
) -> Result<(), TerminationResult> {
    let policy = HostedIdlePolicy {
        local_owner_enabled: |node| terminate_enabled() && local_node().as_deref() == Some(node),
        minimum_idle_minutes: || idle_cleanup_threshold().minutes(),
    };
    if !guard.current(pool, key, record, policy).await {
        return Err(Refused(format!("guard_not_current_{stage}")));
    }
    if !unoccupied().await {
        return Err(Refused(format!("unoccupied_unverified_{stage}")));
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
) -> Result<(), TerminationResult> {
    current(pool, record, idle, "under_fence", &unoccupied).await?;
    if ended {
        return Ok(());
    }
    let (target, read, minutes) = (target.clone(), record.clone(), idle.1.minutes());
    tokio::task::spawn_blocking(move || target.idle_cleanup_proven(&read, minutes))
        .await
        .map_err(|_| Refused("idle_proof_worker_failed".into()))?
        .map_err(|why| Refused(why.as_str().into()))?;
    current(pool, record, idle, "after_proof", unoccupied).await
}
