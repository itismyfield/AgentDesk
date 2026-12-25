//! `GET /api/telemetry/latency-range` returns bucketed p50/p95/max latency
//! for the `pro/latency-range` dashboard kit.

use std::collections::HashMap;

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use chrono::{DateTime, Duration, DurationRound, NaiveDate, NaiveTime, Utc};
use chrono_tz::Asia::Seoul;
use serde::{Deserialize, Serialize};
use serde_json::Number;
use sqlx::{PgPool, Row};

use super::{
    AppState, agent_telemetry, analytics,
    respond::{self, Reply, require_db_pool},
};
use crate::error::{AppError, AppResult};

/// Same target the agent overview uses for its timeline duration chart.
const TURN_TARGET_MS: i64 = 60_000;
const TURN_SCOPE: &str = "turn";
const HOUR_SECS: i64 = 3_600;
/// Seoul is UTC+09:00 throughout the retained telemetry window.
const KST_OFFSET_SECS: i64 = 9 * HOUR_SECS;

#[derive(Debug, Default, Deserialize)]
pub struct LatencyRangeQuery {
    window: Option<String>,
    agent_id: Option<String>,
    scope: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LatencyWindow {
    Day,
    Week,
}

impl LatencyWindow {
    fn parse(raw: Option<&str>) -> Option<Self> {
        let raw = raw.map(str::trim).unwrap_or(Self::Day.label());
        [Self::Day, Self::Week]
            .into_iter()
            .find(|value| value.label() == raw)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Day => "24h",
            Self::Week => "7d",
        }
    }

    fn span_secs(self) -> i64 {
        match self {
            Self::Day => 24 * HOUR_SECS,
            Self::Week => 7 * 24 * HOUR_SECS,
        }
    }
}

const TURN_BUCKET_SQL: &str = "
    SELECT (floor((extract(epoch FROM finished_at) + $4) / $5) * $5 - $4)::bigint AS bucket_epoch,
           COUNT(*)::bigint AS samples,
           percentile_cont(0.5) WITHIN GROUP (ORDER BY duration_ms::double precision) AS p50,
           percentile_cont(0.95) WITHIN GROUP (ORDER BY duration_ms::double precision) AS p95,
           MAX(duration_ms) AS max_ms
    FROM turns
    WHERE finished_at >= $1 AND finished_at < $2
      AND duration_ms >= 0
      AND ($3::text IS NULL OR agent_id = $3)
    GROUP BY 1";

#[derive(Debug, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
struct LatencyBucket {
    bucket_start: DateTime<Utc>,
    count: i64,
    p50_ms: Option<Number>,
    p95_ms: Option<Number>,
    max_ms: Option<i64>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct LatencyRangeResponse {
    window: &'static str,
    scope: &'static str,
    source: &'static str,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    as_of: DateTime<Utc>,
    timezone: &'static str,
    agent_id: Option<String>,
    bucket_ms: i64,
    target_ms: i64,
    buckets: Vec<LatencyBucket>,
}

fn hour_floor(epoch_secs: i64) -> i64 {
    (epoch_secs + KST_OFFSET_SECS).div_euclid(HOUR_SECS) * HOUR_SECS - KST_OFFSET_SECS
}

fn window_end(now: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp(hour_floor(now.timestamp()), 0).unwrap_or(now)
}

async fn load_latency_range(
    pool: &PgPool,
    window: LatencyWindow,
    agent_id: Option<String>,
    now: DateTime<Utc>,
) -> Result<LatencyRangeResponse, sqlx::Error> {
    let end = window_end(now);
    let start = end - Duration::seconds(window.span_secs());
    let first_bucket = hour_floor(start.timestamp());
    let count = (hour_floor(end.timestamp()) - first_bucket) / HOUR_SECS;
    let rows = sqlx::query(TURN_BUCKET_SQL)
        .bind(start)
        .bind(end)
        .bind(agent_id.as_deref())
        .bind(KST_OFFSET_SECS)
        .bind(HOUR_SECS)
        .fetch_all(pool)
        .await?;
    let mut by_bucket = HashMap::with_capacity(rows.len());
    for row in rows {
        let bucket: i64 = row.try_get("bucket_epoch")?;
        let percentile = |column: &str| -> Result<Option<Number>, sqlx::Error> {
            Ok(row
                .try_get::<Option<f64>, _>(column)?
                .and_then(Number::from_f64))
        };
        let samples: i64 = row.try_get("samples")?;
        let max_ms: Option<i64> = row.try_get("max_ms")?;
        by_bucket.insert(
            bucket,
            (samples, percentile("p50")?, percentile("p95")?, max_ms),
        );
    }
    let buckets = (0..count)
        .map(|index| {
            let epoch = first_bucket + index * HOUR_SECS;
            let (count, p50_ms, p95_ms, max_ms) =
                by_bucket.remove(&epoch).unwrap_or((0, None, None, None));
            LatencyBucket {
                bucket_start: DateTime::from_timestamp(epoch, 0).unwrap_or(now),
                count,
                p50_ms,
                p95_ms,
                max_ms,
            }
        })
        .collect();
    Ok(LatencyRangeResponse {
        window: window.label(),
        scope: TURN_SCOPE,
        source: "turns.duration_ms",
        window_start: start,
        window_end: end,
        as_of: now,
        timezone: Seoul.name(),
        agent_id,
        bucket_ms: HOUR_SECS * 1_000,
        target_ms: TURN_TARGET_MS,
        buckets,
    })
}

/// Reuses the analytics 60s in-process cache and ETag revalidation.
pub async fn latency_range(
    State(state): State<AppState>,
    Query(params): Query<LatencyRangeQuery>,
    headers: HeaderMap,
) -> Result<Response, Reply> {
    let window = LatencyWindow::parse(params.window.as_deref())
        .ok_or_else(|| respond::error(StatusCode::BAD_REQUEST, "window must be 24h or 7d"))?;
    if params
        .scope
        .as_deref()
        .is_some_and(|scope| scope.trim() != TURN_SCOPE)
    {
        return Err(respond::error(
            StatusCode::BAD_REQUEST,
            "scope must be turn",
        ));
    }
    let agent_id = respond::trimmed_nonempty(params.agent_id.as_deref()).map(str::to_owned);
    let now = Utc::now();
    let cache_key = serde_json::json!([
        "latency_range",
        window.label(),
        TURN_SCOPE,
        agent_id,
        window_end(now)
    ])
    .to_string();
    analytics::cached_response(&headers, cache_key, async {
        let pool = state.pg_pool_ref().ok_or_else(respond::pool_unavailable)?;
        load_latency_range(pool, window, agent_id, now)
            .await
            .map_err(|error| {
                respond::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("latency query failed: {error}"),
                )
            })
    })
    .await
}

#[derive(Deserialize)]
pub(super) struct TimeSplitQuery {
    window: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct ToolActivityQuery {
    days: Option<i64>,
    kind: Option<String>,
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
    analytics::cached_response(&headers, cache_key, async {
        agent_telemetry::load_time_split(
            require_db_pool(state.pg_pool_ref())?,
            agent_id,
            window.label(),
            Duration::seconds(window.span_secs()),
            window_end,
            as_of,
        )
        .await
    })
    .await
}

pub(super) async fn tool_activity(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    Query(params): Query<ToolActivityQuery>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let kind = match params.kind.as_deref().map(str::trim).unwrap_or("tool") {
        "tool" => "tool",
        "skill" => "skill",
        _ => return Err(AppError::bad_request("kind must be tool or skill")),
    };
    let days = params.days.unwrap_or(14).clamp(1, 90);
    let as_of = Utc::now();
    let today = as_of.with_timezone(&Seoul).date_naive();
    let cache_key =
        serde_json::json!(["agent_tool_activity", agent_id, kind, days, today]).to_string();
    analytics::cached_response(&headers, cache_key, async {
        let dates: Vec<NaiveDate> = (0..days)
            .rev()
            .map(|age| today - Duration::days(age))
            .collect();
        let end =
            today.and_time(NaiveTime::MIN).and_utc() + Duration::seconds(86_400 - KST_OFFSET_SECS);
        agent_telemetry::load_tool_activity(
            require_db_pool(state.pg_pool_ref())?,
            agent_id,
            kind,
            dates,
            end,
            as_of,
        )
        .await
    })
    .await
}
