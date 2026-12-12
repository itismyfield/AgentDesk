//! Storage and memory maintenance jobs, scheduled by `server::maintenance`.

pub mod checkpoint_retention;
pub mod jobs;

pub mod runtime_retention;

pub async fn run_thirty_second_maintenance_pg(pool: &sqlx::PgPool) {
    if let Err(error) =
        super::dispatches::notify_recovery::maintain_unsent_notifications_pg(pool).await
    {
        tracing::warn!(target: "policy", "[tick30s] I-0 error: {error}");
    }
    if let Err(error) = super::stale_turn_reconciler::maintain_policy_sessions_pg(pool) {
        tracing::warn!(target: "policy", "[tick30s] I error: {error}");
    }
    if let Err(error) = crate::supervisor::orphan_recovery::maintain_orphan_dispatches_pg(pool) {
        tracing::warn!(target: "policy", "[tick30s] K error: {error}");
    }
}
