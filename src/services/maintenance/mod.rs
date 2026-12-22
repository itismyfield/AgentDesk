//! Storage and memory maintenance jobs, scheduled by `server::maintenance`.

pub mod checkpoint_retention;
#[path = "jobs/local_retention.rs"]
pub mod jobs;

pub mod runtime_retention;

pub async fn run_thirty_second_maintenance_pg(pool: &sqlx::PgPool) {
    if let Err(error) = super::stale_turn_reconciler::maintain_policy_sessions_pg(pool).await {
        tracing::warn!(target: "policy", "[tick30s] I error: {error}");
    }
}
