//! Storage and memory maintenance jobs, scheduled by `server::maintenance`.

pub mod checkpoint_retention;
pub mod jobs;

pub mod runtime_retention;
#[cfg(unix)]
pub mod transcript_cleanup;

pub async fn run_thirty_second_maintenance_pg(pool: &sqlx::PgPool) {
    if let Err(error) = super::stale_turn_reconciler::maintain_policy_sessions_pg(pool).await {
        tracing::warn!(target: "policy", "[tick30s] I error: {error}");
    }
}
