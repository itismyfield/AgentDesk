use axum::{Json, extract::State};
use serde::Serialize;

use super::AppState;
use crate::server::maintenance::MaintenanceJobStatus;

async fn read_kv_str(state: &AppState, key: &str) -> String {
    let Some(pool) = state.pg_pool_ref() else {
        return "unknown".to_string();
    };
    sqlx::query_scalar::<_, Option<String>>("SELECT value FROM kv_meta WHERE key = $1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!("[cron_api] read kv_meta {key} from postgres failed: {error}");
            None
        })
        .flatten()
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct CronJobsResponse {
    jobs: Vec<CronJob>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum CronJob {
    Cron {
        id: String,
        name: String,
        enabled: bool,
        schedule: CronSchedule,
        state: CronJobState,
    },
    Maintenance(MaintenanceJobStatus),
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CronSchedule {
    kind: &'static str,
    every_ms: i64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CronJobState {
    status: &'static str,
    last_status: String,
    last_run_at_ms: Option<i64>,
    next_run_at_ms: Option<i64>,
}

async fn build_cron_jobs(state: &AppState) -> Vec<CronJob> {
    let mut jobs = Vec::new();
    let minutes = state.config.github.sync_interval_minutes;
    if state.pg_pool.is_some() && minutes > 0 {
        let every_ms = (minutes as i64) * 60_000;
        let last_ms: i64 = read_kv_str(state, "last_tick_github_sync_ms")
            .await
            .parse()
            .unwrap_or(0);
        let at = |ms: i64| (last_ms != 0).then_some(ms);
        jobs.push(CronJob::Cron {
            id: "github_issue_card_sync".to_string(),
            name: "GitHub issue sync".to_string(),
            enabled: true,
            schedule: CronSchedule {
                kind: "every",
                every_ms,
            },
            state: CronJobState {
                status: "active",
                last_status: read_kv_str(state, "last_tick_github_sync_status").await,
                last_run_at_ms: at(last_ms),
                next_run_at_ms: at(last_ms + every_ms),
            },
        });
    }
    let Some(pool) = state.pg_pool_ref() else {
        return jobs;
    };
    jobs.extend(
        crate::server::maintenance::list_job_statuses_pg(pool.clone())
            .await
            .into_iter()
            .map(CronJob::Maintenance),
    );
    jobs
}

/// GET /api/cron-jobs
pub async fn list_cron_jobs(State(state): State<AppState>) -> Json<CronJobsResponse> {
    Json(CronJobsResponse {
        jobs: build_cron_jobs(&state).await,
    })
}

/// GET /api/agents/{id}/cron — agent-specific cron jobs
pub async fn agent_cron_jobs(
    State(state): State<AppState>,
    axum::extract::Path(_): axum::extract::Path<String>,
) -> Json<CronJobsResponse> {
    list_cron_jobs(State(state)).await
}
