use crate::config::session_hosts::{idle_cleanup_threshold, local_node};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::session_host::HerdrTarget;
use crate::services::session_host::herdr_host::{HostedIdleGuard, HostedIdlePolicy};
use crate::services::session_host::operation_policy::terminate_enabled;
use crate::services::turn_orchestrator::native_settlement::{AttemptId, OriginalGroup};
use sqlx::PgPool;

pub(super) async fn native_group(
    shared: &super::SharedData,
    turn: &super::CapturedTurn,
    record: &HostedExecution,
) -> Option<(AttemptId, OriginalGroup)> {
    let owners = shared.restart.native_channel_owners.get()?;
    let owner = owners.existing(turn.key.channel_id.get()).await.ok()??;
    let state = owner.lock().await;
    let settlement = state.settlement();
    let mut matching = settlement.attempts().filter_map(|(id, attempt)| {
        let fence = settlement.control_fence(id)?;
        let episode = fence.episode();
        if episode.user_message_id != turn.key.user_msg_id
            || Some(episode.turn_nonce.as_str()) != turn.nonce()
            || fence.execution_nonce() != record.execution_nonce
        {
            return None;
        }
        Some((id.clone(), attempt.attribution.as_ref()?.original_group()))
    });
    let group = matching.next()?;
    matching.next().is_none().then_some(group)
}

pub(super) async fn current<F: Future<Output = bool>>(
    pool: &PgPool,
    record: &HostedExecution,
    (key, guard): (&str, &HostedIdleGuard),
    stage: &'static str,
    unoccupied: impl FnOnce() -> F,
) -> Result<(), String> {
    let policy = HostedIdlePolicy {
        local_owner_enabled: |node| terminate_enabled() && local_node().as_deref() == Some(node),
        minimum_idle_minutes: || idle_cleanup_threshold().minutes(),
    };
    if !guard.current(pool, key, record, policy).await {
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
