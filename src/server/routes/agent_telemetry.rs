use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
};
use chrono::{DateTime, Duration, DurationRound, NaiveDate, NaiveTime, Utc};
use chrono_tz::Asia::Seoul;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use super::{
    AppState, analytics,
    respond::require_db_pool,
    telemetry_latency::{KST_OFFSET_SECS, LatencyWindow},
};
use crate::{
    db::agents::load_agent_channel_bindings_pg,
    error::{AppError, AppResult},
};

const SNAPSHOT: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";

macro_rules! covered_sql {
    ($state:literal) => {
        concat!(
            "COALESCE(range_agg(tstzrange(date_trunc('milliseconds', lo),
                                          date_trunc('milliseconds', hi)))
                      FILTER (WHERE state = '",
            $state,
            "'), '{}') * tstzmultirange(tstzrange($2, $3)) AS ",
            $state
        )
    };
}

macro_rules! total_ms_sql {
    ($set:literal) => {
        concat!(
            "(SELECT COALESCE(SUM(EXTRACT(EPOCH FROM upper(r) - lower(r)) * 1000), 0)::bigint
              FROM unnest(",
            $set,
            ") r)"
        )
    };
}

const TIME_SPLIT_SQL: &str = concat!(
    "WITH turn AS (
         SELECT t.turn_id, t.finished_at AS hi,
                CASE WHEN t.finished_at = t.started_at AND t.duration_ms > 0
                     THEN t.finished_at - t.duration_ms * INTERVAL '1 millisecond'
                     ELSE t.started_at END AS lo
         FROM turns t
         WHERE t.finished_at > $2 AND t.started_at < $3
           AND (t.agent_id = $1 OR (t.agent_id IS NULL
                AND (t.channel_id = ANY($4) OR t.thread_id = ANY($4))))
     ), tool AS (
         SELECT turn.lo + span.offset_ms * INTERVAL '1 millisecond' AS lo,
                LEAST(turn.hi, turn.lo
                      + (span.offset_ms + span.exec_ms) * INTERVAL '1 millisecond') AS hi,
                COALESCE(span.exec_ms > 0 AND span.offset_ms >= 0, FALSE) AS timed
         FROM turn JOIN session_transcripts st USING (turn_id)
         CROSS JOIN LATERAL
             jsonb_path_query(st.events_json, '$[*] ? (@.kind == \"tool_use\")') AS event
         CROSS JOIN LATERAL (SELECT (event->>'offset_ms')::bigint AS offset_ms,
                                    (event->>'exec_ms')::bigint AS exec_ms) span
     ), decision AS (
         SELECT r.created_at AS lo,
                COALESCE(LEAST(r.closed_at, MIN(s.created_at)), $3) AS hi
         FROM decision_requests r
         LEFT JOIN decision_input_events s
                ON s.request_id = r.request_id AND s.kind = 'selection'
         WHERE r.requester_agent_id = $1 AND NOT r.record_only AND r.created_at < $3
           AND (r.closed_at IS NULL OR r.closed_at > $2)
         GROUP BY r.request_id
         HAVING COALESCE(LEAST(r.closed_at, MIN(s.created_at)), $3) > $2
     ), span AS (
         SELECT 'turns' AS state, lo, hi FROM turn
         UNION ALL SELECT 'tools', lo, hi FROM tool WHERE timed
         UNION ALL SELECT 'decisions', lo, hi FROM decision
         UNION ALL SELECT 'sessions', created_at, last_heartbeat FROM sessions
         WHERE agent_id = $1 AND created_at < $3 AND last_heartbeat > $2
     ), covered AS (
         SELECT ",
    covered_sql!("turns"),
    ", ",
    covered_sql!("tools"),
    ", ",
    covered_sql!("decisions"),
    ", ",
    covered_sql!("sessions"),
    " FROM span WHERE lo < hi
     )
     SELECT ",
    total_ms_sql!("turns - tools"),
    " AS working_ms, ",
    total_ms_sql!("tools"),
    " AS tool_calls_ms, ",
    total_ms_sql!("decisions - turns"),
    " AS waiting_human_ms, ",
    total_ms_sql!("sessions - turns - decisions"),
    " AS idle_ms,
            (SELECT COUNT(*) FROM turn) AS turns_count,
            (SELECT COUNT(*) FROM tool WHERE timed) AS tool_timed_count,
            (SELECT COUNT(*) FROM tool WHERE NOT timed) AS tool_untimed_count,
            (SELECT COUNT(*) FROM decision) AS decisions_count
     FROM covered"
);

macro_rules! daily_matrix_sql {
    ($calls:literal) => {
        concat!(
            "WITH call AS (",
            $calls,
            "), daily_count AS (
                 SELECT name, (at AT TIME ZONE 'Asia/Seoul')::date AS day, COUNT(*) AS calls
                 FROM call WHERE name <> '' GROUP BY 1, 2
             ), top_name AS (
                 SELECT name, SUM(calls)::bigint AS total_calls
                 FROM daily_count GROUP BY name ORDER BY total_calls DESC, name LIMIT 20
             ), matrix AS (
                 SELECT name, total_calls,
                        ARRAY_AGG(COALESCE(calls, 0) ORDER BY day) AS daily
                 FROM top_name CROSS JOIN UNNEST($4::date[]) AS day
                 LEFT JOIN daily_count USING (name, day)
                 GROUP BY name, total_calls
             )
             SELECT name, daily[CARDINALITY(daily)] AS today_calls, total_calls, daily
             FROM matrix ORDER BY total_calls DESC, name"
        )
    };
}

const TOOL_ACTIVITY_SQL: &str = daily_matrix_sql!(
    "SELECT BTRIM(event->>'tool_name') AS name, st.created_at AS at
     FROM session_transcripts st
     CROSS JOIN LATERAL
         jsonb_path_query(st.events_json, '$[*] ? (@.kind == \"tool_use\")') AS event
     WHERE (st.agent_id = $1 OR (st.agent_id IS NULL AND st.channel_id = ANY($5)))
       AND st.created_at >= $2 AND st.created_at < $3"
);

const SKILL_ACTIVITY_SQL: &str = daily_matrix_sql!(
    "SELECT LTRIM(BTRIM(skill_id), '/') AS name, used_at AS at
     FROM skill_usage
     WHERE agent_id = $1 AND used_at >= $2 AND used_at < $3"
);

#[derive(Deserialize)]
pub(super) struct TimeSplitQuery {
    window: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
struct StateTotals {
    working_ms: i64,
    tool_calls_ms: i64,
    waiting_human_ms: i64,
    idle_ms: i64,
}

#[derive(Serialize, sqlx::FromRow)]
struct TimeSplitCoverage {
    turns_count: i64,
    tool_timed_count: i64,
    tool_untimed_count: i64,
    decisions_count: i64,
}

#[derive(sqlx::FromRow)]
struct TimeSplitRow {
    #[sqlx(flatten)]
    totals: StateTotals,
    #[sqlx(flatten)]
    coverage: TimeSplitCoverage,
}

#[derive(Serialize)]
struct AgentTimeSplitResponse {
    agent_id: String,
    window: &'static str,
    source: &'static str,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    as_of: DateTime<Utc>,
    timezone: &'static str,
    window_ms: i64,
    #[serde(flatten)]
    totals: StateTotals,
    unknown_ms: i64,
    coverage: TimeSplitCoverage,
}

#[derive(Deserialize)]
pub(super) struct ToolActivityQuery {
    days: Option<i64>,
    kind: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
struct ToolActivitySeries {
    name: String,
    today_calls: i64,
    total_calls: i64,
    daily: Vec<i64>,
}

#[derive(Serialize)]
struct ToolActivityResponse {
    agent_id: String,
    kind: &'static str,
    source: &'static str,
    days: i64,
    timezone: &'static str,
    as_of: DateTime<Utc>,
    dates: Vec<NaiveDate>,
    series: Vec<ToolActivitySeries>,
}

async fn agent_channels(pool: &PgPool, id: &str) -> AppResult<Vec<String>> {
    load_agent_channel_bindings_pg(pool, id)
        .await
        .map_err(query_error)?
        .map(|bindings| bindings.all_channels())
        .ok_or_else(|| AppError::not_found("agent not found"))
}

fn query_error(error: sqlx::Error) -> AppError {
    AppError::database(format!("agent telemetry query failed: {error}"))
}

pub(super) async fn time_split(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Query(params): Query<TimeSplitQuery>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let window = LatencyWindow::parse(params.window.as_deref())
        .ok_or_else(|| AppError::bad_request("window must be 24h or 7d"))?;
    let as_of = Utc::now();
    let window_end = as_of.duration_trunc(Duration::minutes(1)).unwrap_or(as_of);
    let cache_key =
        serde_json::json!(["agent_time_split", agent_id, window.label(), window_end]).to_string();
    if let Some(entry) = analytics::read_analytics_cache(&cache_key) {
        return Ok(analytics::build_analytics_response(&headers, &entry, "hit"));
    }
    let pool = require_db_pool(state.pg_pool_ref())?;
    let channels = agent_channels(pool, &agent_id).await?;
    let span = Duration::seconds(window.span_secs());
    let window_start = window_end - span;
    let mut tx = pool.begin_with(SNAPSHOT).await.map_err(query_error)?;
    let TimeSplitRow { totals, coverage } = sqlx::query_as(TIME_SPLIT_SQL)
        .bind(&agent_id)
        .bind(window_start)
        .bind(window_end)
        .bind(channels)
        .fetch_one(&mut *tx)
        .await
        .map_err(query_error)?;
    tx.commit().await.map_err(query_error)?;
    let window_ms = span.num_milliseconds();
    let unknown_ms = window_ms
        - totals.working_ms
        - totals.tool_calls_ms
        - totals.waiting_human_ms
        - totals.idle_ms;
    let body = AgentTimeSplitResponse {
        agent_id,
        window: window.label(),
        source: "turns+session_transcripts+decision_requests+sessions",
        window_start,
        window_end,
        as_of,
        timezone: Seoul.name(),
        window_ms,
        totals,
        unknown_ms,
        coverage,
    };
    Ok(analytics::cache_miss_response(&headers, cache_key, body))
}

pub(super) async fn tool_activity(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Query(params): Query<ToolActivityQuery>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let (kind, source) = match params.kind.as_deref().map(str::trim).unwrap_or("tool") {
        "tool" => ("tool", "session_transcripts.events_json"),
        "skill" => ("skill", "skill_usage"),
        _ => return Err(AppError::bad_request("kind must be tool or skill")),
    };
    let days = params.days.unwrap_or(14).clamp(1, 90);
    let as_of = Utc::now();
    let today = as_of.with_timezone(&Seoul).date_naive();
    let cache_key =
        serde_json::json!(["agent_tool_activity", agent_id, kind, days, today]).to_string();
    if let Some(entry) = analytics::read_analytics_cache(&cache_key) {
        return Ok(analytics::build_analytics_response(&headers, &entry, "hit"));
    }
    let pool = require_db_pool(state.pg_pool_ref())?;
    let channels = agent_channels(pool, &agent_id).await?;
    let end =
        today.and_time(NaiveTime::MIN).and_utc() + Duration::seconds(86_400 - KST_OFFSET_SECS);
    let dates: Vec<NaiveDate> = (0..days)
        .rev()
        .map(|age| today - Duration::days(age))
        .collect();
    let mut query = sqlx::query_as(match kind {
        "skill" => SKILL_ACTIVITY_SQL,
        _ => TOOL_ACTIVITY_SQL,
    })
    .bind(&agent_id)
    .bind(end - Duration::days(days))
    .bind(end)
    .bind(&dates);
    if kind == "tool" {
        query = query.bind(channels);
    }
    let series = query.fetch_all(pool).await.map_err(query_error)?;
    let body = ToolActivityResponse {
        agent_id,
        kind,
        source,
        days,
        timezone: Seoul.name(),
        as_of,
        dates,
        series,
    };
    Ok(analytics::cache_miss_response(&headers, cache_key, body))
}
