use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListRoutinesQuery {
    pub caller_channel_id: Option<u64>,
    pub agent_id: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ListRunsQuery {
    pub limit: Option<i64>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize, serde::Serialize)]
pub struct RoutineMetricsQuery {
    pub agent_id: Option<String>,
    pub since: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct RoutineRunArchiveQuery {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub date: Option<NaiveDate>,
    pub limit: Option<i64>,
}

#[cfg(test)]
#[path = "routines/execution_mode_http_tests.rs"]
mod execution_mode_http_tests;
#[path = "routines/handlers.rs"]
pub(super) mod handlers;
mod hook;
pub(super) use hook::routine_hook;
#[path = "routines/helpers.rs"]
mod helpers;

pub use self::handlers::{
    attach_routine, detach_routine, list_routine_runs, list_routines, patch_routine, pause_routine,
    resume_routine, routine_metrics, routine_run_archive, run_routine_now, watch_receipt,
};
