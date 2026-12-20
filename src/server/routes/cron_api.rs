use axum::{Json, extract::State};
use serde::Serialize;
use sqlx::Row;

use super::AppState;
use crate::server::cron_catalog::CronJobDescriptor;
use crate::server::maintenance::MaintenanceJobStatus;

/// Read a kv_meta value as i64.
async fn read_kv_i64(state: &AppState, key: &str) -> i64 {
    read_kv_str(state, key).await.parse().ok().unwrap_or(0)
}

/// Read a kv_meta value as String.
async fn read_kv_str(state: &AppState, key: &str) -> String {
    if let Some(pool) = state.pg_pool_ref() {
        match sqlx::query("SELECT value FROM kv_meta WHERE key = $1")
            .bind(key)
            .fetch_optional(pool)
            .await
        {
            Ok(Some(row)) => {
                if let Ok(value) = row.try_get::<Option<String>, _>("value") {
                    return value.unwrap_or_else(|| "unknown".to_string());
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    "[cron_api] read kv_meta {} from postgres failed: {}",
                    key,
                    error
                );
            }
        }
    }

    "unknown".to_string()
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

fn tick_job(job: CronJobDescriptor, last_ms: i64, status: String) -> CronJob {
    let at = |ms: i64| (last_ms != 0).then_some(ms);
    CronJob::Cron {
        id: job.job_id,
        name: job.name,
        enabled: true,
        schedule: CronSchedule {
            kind: "every",
            every_ms: job.every_ms,
        },
        state: CronJobState {
            status: "active",
            last_status: status,
            last_run_at_ms: at(last_ms),
            next_run_at_ms: at(last_ms + job.every_ms),
        },
    }
}

async fn build_cron_jobs(state: &AppState) -> Vec<CronJob> {
    let mut ticks = Vec::new();
    if state.pg_pool.is_some() {
        let minutes = state.config.github.sync_interval_minutes;
        ticks.extend(crate::server::cron_catalog::github_issue_sync_descriptor(
            minutes,
        ));
    }
    let mut jobs = Vec::new();
    for d in ticks {
        let last_ms = read_kv_i64(state, &format!("last_tick_{}_ms", d.kv_label)).await;
        let status = read_kv_str(state, &format!("last_tick_{}_status", d.kv_label)).await;
        jobs.push(tick_job(d, last_ms, status));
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
