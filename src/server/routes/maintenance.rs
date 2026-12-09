use axum::extract::State;
use serde_json::json;

use super::AppState;
use super::respond::{Reply, ok, pool_unavailable};

/// GET /api/maintenance/jobs
pub async fn list_jobs(State(state): State<AppState>) -> Reply {
    let Some(pool) = state.pg_pool_ref() else {
        return pool_unavailable();
    };
    let jobs = crate::server::maintenance::list_job_statuses_pg(pool.clone()).await;
    ok(json!({ "jobs": jobs }))
}
