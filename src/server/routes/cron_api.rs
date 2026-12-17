use axum::{
    Json,
    extract::{Path, State},
};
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

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct CronJobsResponse {
    jobs: Vec<CronJob>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "source", rename_all = "lowercase")]
enum CronJob {
    Cron(CronTickJob),
    Maintenance(MaintenanceJobStatus),
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
struct CronTickJob {
    id: String,
    name: String,
    enabled: bool,
    schedule: CronTickSchedule,
    state: CronTickState,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
struct CronTickSchedule {
    kind: &'static str,
    every_ms: i64,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
struct CronTickState {
    status: &'static str,
    last_status: String,
    last_run_at_ms: Option<i64>,
    next_run_at_ms: Option<i64>,
}

/// One cron row; a job that never ran has null run times.
fn tick_job(job: CronJobDescriptor, last_ms: i64, status: String) -> CronJob {
    let at = |ms: i64| (last_ms != 0).then_some(ms);
    CronJob::Cron(CronTickJob {
        id: job.job_id,
        name: job.name,
        enabled: true,
        schedule: CronTickSchedule {
            kind: "every",
            every_ms: job.every_ms,
        },
        state: CronTickState {
            status: "active",
            last_status: status,
            last_run_at_ms: at(last_ms),
            next_run_at_ms: at(last_ms + job.every_ms),
        },
    })
}

async fn build_cron_jobs(state: &AppState, _agent_filter: Option<&str>) -> Vec<CronJob> {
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
        jobs: build_cron_jobs(&state, None).await,
    })
}

/// GET /api/agents/{id}/cron — agent-specific cron jobs
pub async fn agent_cron_jobs(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
) -> Json<CronJobsResponse> {
    Json(CronJobsResponse {
        jobs: build_cron_jobs(&state, Some(&agent_id)).await,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cron_tick_response_preserves_source_schedule_and_unrun_times() {
        let job = crate::server::cron_catalog::github_issue_sync_descriptor(7).unwrap();
        let response = CronJobsResponse {
            jobs: vec![tick_job(job, 0, "unknown".into())],
        };
        assert_eq!(
            serde_json::to_value(response).unwrap(),
            json!({"jobs": [{
                "id": "github_issue_card_sync",
                "name": "GitHub issue sync",
                "source": "cron",
                "enabled": true,
                "schedule": {"kind": "every", "everyMs": 420000},
                "state": {"status": "active", "lastStatus": "unknown", "lastRunAtMs": null, "nextRunAtMs": null}
            }]}),
        );
    }
}
