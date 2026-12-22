use super::{AppState, analytics, telemetry_latency::LatencyWindow};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::Asia::Seoul;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgConnection, PgPool};

#[derive(Deserialize)]
pub(super) struct WindowQuery {
    window: Option<String>,
}

#[derive(Default, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    #[default]
    Tool,
    Skill,
}

#[derive(Deserialize)]
pub(super) struct ActivityQuery {
    #[serde(default)]
    kind: Kind,
    days: Option<i64>,
}

enum Metric {
    Split(LatencyWindow),
    Activity(Kind, i64),
}

#[derive(sqlx::FromRow, Serialize)]
struct TimeSplitCoverage {
    turns_count: i64,
    tool_timed_count: i64,
    tool_untimed_count: i64,
    decisions_count: i64,
}

#[derive(sqlx::FromRow, Serialize)]
struct TimeTotals {
    working_ms: i64,
    tool_calls_ms: i64,
    waiting_human_ms: i64,
    idle_ms: i64,
    #[sqlx(flatten)]
    coverage: TimeSplitCoverage,
}

#[derive(Serialize)]
struct AgentTimeSplitResponse<'a> {
    agent_id: &'a str,
    window: &'static str,
    source: &'static str,
    timezone: &'static str,
    as_of: DateTime<Utc>,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    window_ms: i64,
    unknown_ms: i64,
    #[serde(flatten)]
    totals: TimeTotals,
}

#[derive(sqlx::FromRow, Serialize)]
struct ToolActivitySeries {
    name: String,
    total_calls: i64,
    today_calls: i64,
    daily: Vec<i64>,
}

#[derive(Serialize)]
struct ToolActivityResponse<'a> {
    agent_id: &'a str,
    kind: Kind,
    source: &'static str,
    days: i64,
    timezone: &'static str,
    as_of: DateTime<Utc>,
    dates: Vec<NaiveDate>,
    series: Vec<ToolActivitySeries>,
}

macro_rules! daily_matrix_sql {
    ($source:literal) => {
        concat!(
            "WITH events(name, at) AS (", $source,
            "), daily AS (
                SELECT name, (at AT TIME ZONE 'Asia/Seoul')::date AS day, count(*) AS calls
                FROM events WHERE name <> '' GROUP BY 1, 2
            ), top_items AS (
                SELECT name, sum(calls)::bigint AS total_calls FROM daily GROUP BY name
                ORDER BY total_calls DESC, name LIMIT 20
            )
            SELECT t.name, t.total_calls, array_agg(coalesce(d.calls, 0) ORDER BY dates.day) AS daily,
                   coalesce(max(d.calls) FILTER (WHERE dates.day = $3::date - 1), 0) AS today_calls
            FROM top_items t CROSS JOIN unnest($4::date[]) AS dates(day)
            LEFT JOIN daily d ON d.name = t.name AND d.day = dates.day
            GROUP BY t.name, t.total_calls ORDER BY t.total_calls DESC, t.name"
        )
    };
}

const TOOL_MATRIX: &str = daily_matrix_sql!(
    "SELECT btrim(e->>'tool_name'), st.created_at
     FROM session_transcripts st CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(st.events_json) = 'array' THEN st.events_json ELSE '[]'::jsonb END) e
     WHERE st.created_at >= ($2::date::timestamp AT TIME ZONE 'Asia/Seoul')
       AND st.created_at < ($3::date::timestamp AT TIME ZONE 'Asia/Seoul')
       AND (st.agent_id = $1 OR (st.agent_id IS NULL AND st.channel_id = ANY($5)))
       AND e->>'kind' = 'tool_use' AND jsonb_typeof(e->'tool_name') = 'string'"
);

const SKILL_MATRIX: &str = daily_matrix_sql!(
    "SELECT ltrim(btrim(skill_id), '/'), used_at FROM skill_usage WHERE agent_id = $1
       AND used_at >= ($2::date::timestamp AT TIME ZONE 'Asia/Seoul')
       AND used_at < ($3::date::timestamp AT TIME ZONE 'Asia/Seoul')"
);

async fn load_agent_tool_activity<'a>(
    db: &mut PgConnection,
    id: &'a str,
    channels: &[String],
    kind: Kind,
    days: i64,
    now: DateTime<Utc>,
) -> Result<ToolActivityResponse<'a>, sqlx::Error> {
    let today = now.with_timezone(&Seoul).date_naive();
    let first = today - Duration::days(days - 1);
    let dates: Vec<_> = (0..days).map(|i| first + Duration::days(i)).collect();
    let (sql, source) = match kind {
        Kind::Skill => (SKILL_MATRIX, "skill_usage"),
        Kind::Tool => (TOOL_MATRIX, "session_transcripts.events_json"),
    };
    let query = sqlx::query_as::<_, ToolActivitySeries>(sql)
        .bind(id)
        .bind(first)
        .bind(today + Duration::days(1))
        .bind(&dates);
    let series = match kind {
        Kind::Tool => query.bind(channels),
        Kind::Skill => query,
    }
    .fetch_all(db)
    .await?;
    Ok(ToolActivityResponse {
        agent_id: id,
        kind,
        source,
        days,
        timezone: Seoul.name(),
        as_of: now,
        dates,
        series,
    })
}

async fn load_agent_time_split<'a>(
    db: &mut PgConnection,
    id: &'a str,
    channels: &[String],
    window: LatencyWindow,
    now: DateTime<Utc>,
) -> Result<AgentTimeSplitResponse<'a>, sqlx::Error> {
    let end = DateTime::from_timestamp_millis(now.timestamp_millis()).unwrap_or(now);
    let span = Duration::seconds(window.span_secs());
    let start = end - span;
    let totals = sqlx::query_as::<_, TimeTotals>(include_str!("agent_telemetry/time_split.sql"))
        .bind(id)
        .bind(start)
        .bind(end)
        .bind(channels)
        .fetch_one(db)
        .await?;
    let window_ms = span.num_milliseconds();
    let unknown_ms = window_ms
        - totals.working_ms
        - totals.tool_calls_ms
        - totals.waiting_human_ms
        - totals.idle_ms;
    Ok(AgentTimeSplitResponse {
        agent_id: id,
        window: window.label(),
        source: "turns+session_transcripts+decision_requests+sessions",
        timezone: Seoul.name(),
        as_of: now,
        window_start: start,
        window_end: end,
        window_ms,
        unknown_ms,
        totals,
    })
}

impl Metric {
    async fn load(
        self,
        pool: &PgPool,
        id: &str,
        headers: &HeaderMap,
    ) -> Result<Response, sqlx::Error> {
        let mut tx = pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .await?;
        let bindings = crate::db::agents::load_agent_channel_bindings_on(&mut *tx, id).await?;
        let Some(bindings) = bindings else {
            tx.commit().await?;
            return Ok(analytics::analytics_error(
                StatusCode::NOT_FOUND,
                "agent not found".into(),
            ));
        };
        let channels = bindings.all_channels();
        let now = Utc::now();
        let minute = now.timestamp().div_euclid(60);
        let key = match self {
            Self::Split(w) => json!(["agent_time_split", id, w.label(), minute, channels]),
            Self::Activity(k, d) => json!([
                "agent_tool_activity",
                id,
                k,
                d,
                now.with_timezone(&Seoul).date_naive(),
                channels
            ]),
        }
        .to_string();
        if let Some(entry) = analytics::read_analytics_cache(&key) {
            tx.commit().await?;
            return Ok(analytics::build_analytics_response(headers, &entry, "hit"));
        }
        Ok(match self {
            Self::Split(w) => {
                let report = load_agent_time_split(&mut tx, id, &channels, w, now).await?;
                tx.commit().await?;
                analytics::cache_miss_response(headers, key, report)
            }
            Self::Activity(k, d) => {
                let report = load_agent_tool_activity(&mut tx, id, &channels, k, d, now).await?;
                tx.commit().await?;
                analytics::cache_miss_response(headers, key, report)
            }
        })
    }

    async fn respond(self, state: AppState, id: String, headers: HeaderMap) -> Response {
        let Some(pool) = state.pg_pool_ref() else {
            return analytics::analytics_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "postgres pool unavailable".into(),
            );
        };
        self.load(pool, &id, &headers)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "agent telemetry query failed");
                analytics::analytics_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "agent telemetry query failed".into(),
                )
            })
    }
}

pub(super) async fn time_split(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<WindowQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(window) = LatencyWindow::parse(query.window.as_deref()) else {
        return analytics::analytics_error(
            StatusCode::BAD_REQUEST,
            "window must be 24h or 7d".into(),
        );
    };
    Metric::Split(window).respond(state, id, headers).await
}

pub(super) async fn tool_activity(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<ActivityQuery>,
    headers: HeaderMap,
) -> Response {
    Metric::Activity(query.kind, query.days.unwrap_or(14).clamp(1, 90))
        .respond(state, id, headers)
        .await
}
