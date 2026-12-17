use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;

use super::discord_log::RoutineDiscordLogStatus;
use super::execution_mode::ExecutionProjection;
use super::provider_choice::RoutineProviderProjection;
use super::runtime::RoutineRunOutcome;
use super::store::{
    RoutineMetrics, RoutineRecord, RoutineRunDayCounts, RoutineRunRecord, RoutineRunSearchRecord,
};

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RoutineListResponse {
    pub routines: Vec<RoutineListItem>,
    pub default_timeout_secs: u64,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RoutineListItem {
    #[serde(flatten)]
    pub view: RoutineView,
    pub last_run: Option<RoutineRunRecord>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RoutineMetricsResponse {
    pub metrics: RoutineMetrics,
    pub filters: RoutineMetricsFilters,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RoutineMetricsFilters {
    pub agent_id: Option<String>,
    pub since: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RoutineRunArchiveResponse {
    #[cfg_attr(test, ts(type = r#""Asia/Seoul""#))]
    pub timezone: &'static str,
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub days: Vec<RoutineRunDayCounts>,
    pub date: Option<NaiveDate>,
    pub limit: i64,
    pub runs: Vec<RoutineRunSearchRecord>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RoutineRunsResponse {
    pub runs: Vec<RoutineRunRecord>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PatchRoutineResponse {
    pub routine: RoutineView,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RoutineLifecycleResult {
    pub ok: bool,
    pub routine_id: String,
    pub discord_log: RoutineDiscordLogStatus,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RoutineRunNowResponse {
    pub outcome: RoutineRunOutcome,
    pub discord_log: RoutineDiscordLogStatus,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RoutineView {
    #[serde(flatten)]
    pub routine: RoutineRecord,
    #[serde(flatten)]
    pub execution: OptionalResponseFields<ExecutionProjection>,
    #[serde(flatten)]
    pub provider: RoutineProviderProjection,
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct OptionalResponseFields<T>(pub Option<T>);

#[cfg(test)]
impl<T: ts_rs::TS> ts_rs::TS for OptionalResponseFields<T> {
    type WithoutGenerics = Self;
    type OptionInnerType = Self;
    fn name(cfg: &ts_rs::Config) -> String {
        format!("Partial<{}>", T::name(cfg))
    }
    fn inline(cfg: &ts_rs::Config) -> String {
        Self::name(cfg)
    }
    fn inline_flattened(cfg: &ts_rs::Config) -> String {
        Self::name(cfg)
    }
    fn visit_dependencies(visitor: &mut impl ts_rs::TypeVisitor)
    where
        Self: 'static,
    {
        visitor.visit::<T>();
    }
}
