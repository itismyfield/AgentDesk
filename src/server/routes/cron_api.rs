use axum::extract::State;
use serde_json::json;
use sqlx::Row;

use super::AppState;
use super::respond::{Reply, ok};
use crate::server::cron_catalog::CronJobDescriptor;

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

/// One cron row; a job that never ran has null run times.
fn tick_job(job: &CronJobDescriptor, last_ms: i64, status: String) -> serde_json::Value {
    let at = |ms: i64| (last_ms != 0).then_some(ms);
    json!({
        "id": job.job_id,
        "name": job.name,
        "source": "cron",
        "enabled": true,
        "schedule": {"kind": "every", "everyMs": job.every_ms},
        "state": {
            "status": "active",
            "lastStatus": status,
            "lastRunAtMs": at(last_ms),
            "nextRunAtMs": at(last_ms + job.every_ms),
        },
    })
}

/// Build cron job list — 3-tier tick jobs (#127) + legacy per-policy entries.
async fn build_cron_jobs(state: &AppState, _agent_filter: Option<&str>) -> Vec<serde_json::Value> {
    let mut ticks = crate::server::cron_catalog::tier_descriptors();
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
        jobs.push(tick_job(&d, last_ms, status));
    }
    for d in crate::server::cron_catalog::legacy_policy_descriptors(&state.engine) {
        let last_ms = read_kv_i64(state, "last_tick_legacy_ms").await;
        let status = read_kv_str(state, "last_tick_legacy_status").await;
        jobs.push(tick_job(&d, last_ms, status));
    }

    let Some(pool) = state.pg_pool_ref() else {
        return jobs;
    };
    for job in crate::server::maintenance::list_job_statuses_pg(pool.clone()).await {
        match serde_json::to_value(job) {
            // Maintenance jobs carry `source: maintenance`; every other row is `cron`.
            Ok(mut value) => {
                value["source"] = json!("maintenance");
                jobs.push(value);
            }
            Err(error) => {
                tracing::warn!("[cron_api] failed to encode maintenance job status: {error}");
            }
        }
    }
    jobs
}

/// GET /api/cron-jobs
pub async fn list_cron_jobs(State(state): State<AppState>) -> Reply {
    ok(json!({ "jobs": build_cron_jobs(&state, None).await }))
}

/// GET /api/agents/{id}/cron — agent-specific cron jobs
pub async fn agent_cron_jobs(
    State(state): State<AppState>,
    axum::extract::Path(agent_id): axum::extract::Path<String>,
) -> Reply {
    ok(json!({ "jobs": build_cron_jobs(&state, Some(&agent_id)).await }))
}
