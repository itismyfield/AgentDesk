use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::Asia::Seoul;
use serde::Serialize;
use sqlx::PgPool;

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
         SELECT COUNT(*) FILTER (WHERE event->>'kind' = 'tool_use') AS calls,
                COUNT(*) FILTER (WHERE event->>'kind' = 'tool_use'
                                   AND (event->>'exec_ms')::bigint > 0
                                   AND (event->>'offset_ms')::bigint >= 0) AS timed,
                COALESCE(SUM((event->>'exec_ms')::bigint), 0)::bigint AS exec_ms
         FROM turn JOIN session_transcripts st USING (turn_id)
         CROSS JOIN LATERAL
             jsonb_path_query(st.events_json,
                 '$[*] ? (@.kind == \"tool_use\" || @.kind == \"task\")') AS event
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
         UNION ALL SELECT 'decisions', lo, hi FROM decision
         UNION ALL SELECT 'sessions', created_at, last_heartbeat FROM sessions
         WHERE agent_id = $1 AND created_at < $3 AND last_heartbeat > $2
     ), covered AS (
         SELECT ",
    covered_sql!("turns"),
    ", ",
    covered_sql!("decisions"),
    ", ",
    covered_sql!("sessions"),
    " FROM span WHERE lo < hi
     )
     SELECT ",
    total_ms_sql!("turns"),
    " AS working_ms, ",
    total_ms_sql!("decisions - turns"),
    " AS waiting_human_ms, ",
    total_ms_sql!("sessions - turns - decisions"),
    " AS idle_ms,
            (SELECT COUNT(*) FROM turn) AS turns_count,
            tool.exec_ms AS tool_calls_ms, tool.calls AS tool_calls_count, tool.timed AS tool_timed_count,
            tool.calls - tool.timed AS tool_untimed_count,
            (SELECT COUNT(*) FROM decision) AS decisions_count
     FROM covered CROSS JOIN tool"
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

#[derive(Serialize, sqlx::FromRow)]
#[cfg_attr(test, derive(ts_rs::TS))]
struct TimeSplitTotals {
    working_ms: i64,
    waiting_human_ms: i64,
    idle_ms: i64,
    tool_calls_ms: i64,
    tool_calls_count: i64,
}

#[derive(Serialize, sqlx::FromRow)]
#[cfg_attr(test, derive(ts_rs::TS))]
struct TimeSplitCoverage {
    turns_count: i64,
    tool_timed_count: i64,
    tool_untimed_count: i64,
    decisions_count: i64,
}

#[derive(sqlx::FromRow)]
struct TimeSplitRow {
    #[sqlx(flatten)]
    totals: TimeSplitTotals,
    #[sqlx(flatten)]
    coverage: TimeSplitCoverage,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct AgentTimeSplitResponse {
    agent_id: String,
    window: &'static str,
    source: &'static str,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    as_of: DateTime<Utc>,
    timezone: &'static str,
    window_ms: i64,
    #[serde(flatten)]
    totals: TimeSplitTotals,
    unknown_ms: i64,
    coverage: TimeSplitCoverage,
}

#[derive(Serialize, sqlx::FromRow)]
#[cfg_attr(test, derive(ts_rs::TS))]
struct ToolActivitySeries {
    name: String,
    today_calls: i64,
    total_calls: i64,
    daily: Vec<i64>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct ToolActivityResponse {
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

pub(super) async fn load_time_split(
    pool: &PgPool,
    agent_id: String,
    window: &'static str,
    span: Duration,
    window_end: DateTime<Utc>,
    as_of: DateTime<Utc>,
) -> AppResult<AgentTimeSplitResponse> {
    let channels = agent_channels(pool, &agent_id).await?;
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
    let unknown_ms = window_ms - totals.working_ms - totals.waiting_human_ms - totals.idle_ms;
    Ok(AgentTimeSplitResponse {
        agent_id,
        window,
        source: "turns+session_transcripts+decision_requests+sessions",
        window_start,
        window_end,
        as_of,
        timezone: Seoul.name(),
        window_ms,
        totals,
        unknown_ms,
        coverage,
    })
}

pub(super) async fn load_tool_activity(
    pool: &PgPool,
    agent_id: String,
    kind: &'static str,
    dates: Vec<NaiveDate>,
    end: DateTime<Utc>,
    as_of: DateTime<Utc>,
) -> AppResult<ToolActivityResponse> {
    let channels = agent_channels(pool, &agent_id).await?;
    let days = dates.len() as i64;
    let (sql, source) = match kind {
        "skill" => (SKILL_ACTIVITY_SQL, "skill_usage"),
        _ => (TOOL_ACTIVITY_SQL, "session_transcripts.events_json"),
    };
    let mut query = sqlx::query_as(sql)
        .bind(&agent_id)
        .bind(end - Duration::days(days))
        .bind(end)
        .bind(&dates);
    if kind == "tool" {
        query = query.bind(channels);
    }
    let series = query.fetch_all(pool).await.map_err(query_error)?;
    Ok(ToolActivityResponse {
        agent_id,
        kind,
        source,
        days,
        timezone: Seoul.name(),
        as_of,
        dates,
        series,
    })
}
