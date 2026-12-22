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

use super::{AppState, agent_telemetry, analytics, respond::require_db_pool};
use crate::error::{AppError, AppResult};

/// Same target the agent overview uses for its timeline duration chart.
const TURN_TARGET_MS: i64 = 60_000;
/// Half of the watcher first-relay timeout (`watcher_latency::ATTACH_TIMEOUT`).
const DISCORD_RELAY_TARGET_MS: i64 = 30_000;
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
pub(crate) enum LatencyWindow {
    Day,
    Week,
}

impl LatencyWindow {
    fn parse(raw: Option<&str>) -> Option<Self> {
        match raw.map(str::trim).unwrap_or("24h") {
            "24h" => Some(Self::Day),
            "7d" => Some(Self::Week),
            _ => None,
        }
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

/// Wraps a `samples(at, ms)` query in the bucket aggregation; `$4` is the
/// KST offset and `$5` the bucket width in seconds.
macro_rules! latency_bucket_sql {
    ($samples:expr) => {
        concat!(
            "WITH samples AS (",
            $samples,
            ") SELECT (floor((extract(epoch FROM at) + $4) / $5) * $5 - $4)::bigint AS bucket_epoch,
                COUNT(*)::bigint AS samples,
                percentile_cont(0.5) WITHIN GROUP (ORDER BY ms::double precision) AS p50,
                percentile_cont(0.95) WITHIN GROUP (ORDER BY ms::double precision) AS p95,
                MAX(ms) AS max_ms
             FROM samples
             GROUP BY 1"
        )
    };
}

/// Numeric bridge relay spans in `[$1, $2]`. Aggregation is limited to the
/// turn bridge: watcher-owned relays record no turn-start-relative span.
macro_rules! bridge_relay_rows_sql {
    () => {
        // `idx_observability_events_created_at` bounds the span scan to events
        // created within the window.
        "FROM observability_events e
         WHERE e.created_at >= $1 AND e.created_at <= $2
           AND e.event_type = 'bridge_latency_spans'
           AND jsonb_typeof(e.payload_json->'turn_start_to_first_relay_ms') = 'number'"
    };
}

/// Agent of a row recorded before turn ids were stamped, or NULL when no turn
/// or turns of several agents could have emitted it (see `bucket_sql`).
macro_rules! legacy_relay_agent_sql {
    () => {
        // The bridge emits at loop exit, before `finished_at` is persisted.
        // Allow 60 seconds for a span flushed after the turn has finished.

        // A candidate starts by emission and finishes by 10 minutes after it,
        // bounding the lookup on `idx_turns_finished_at`.
        "(SELECT CASE
              WHEN COUNT(*) = COUNT(t.agent_id) AND COUNT(DISTINCT t.agent_id) = 1
              THEN MIN(t.agent_id)
          END
          FROM turns t
          WHERE (t.channel_id = e.channel_id OR t.thread_id = e.channel_id)
            AND t.started_at <= e.created_at
            AND t.finished_at >= e.created_at - interval '60 seconds'
            AND t.finished_at <= e.created_at + interval '10 minutes')"
    };
}

/// Legacy (no `turn_id`) bridge relay rows in `[$1, $2]` that no agent owns;
/// they appear only in unfiltered buckets.
const UNATTRIBUTED_RELAY_SQL: &str = concat!(
    "SELECT COUNT(*)::bigint AS unattributed ",
    bridge_relay_rows_sql!(),
    " AND e.turn_id IS NULL AND ",
    legacy_relay_agent_sql!(),
    " IS NULL"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LatencyScope {
    Turn,
    DiscordRelay,
}

impl LatencyScope {
    fn parse(raw: Option<&str>) -> Option<Self> {
        match raw.map(str::trim).unwrap_or("turn") {
            "turn" => Some(Self::Turn),
            "discord_relay" => Some(Self::DiscordRelay),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::DiscordRelay => "discord_relay",
        }
    }

    /// Recorded sample the scope aggregates. Watcher-owned relays record no
    /// turn-start-relative span, so `discord_relay` covers bridge relays only.
    fn source(self) -> &'static str {
        match self {
            Self::Turn => "turns.duration_ms",
            Self::DiscordRelay => "turn_bridge.turn_start_to_first_relay_ms",
        }
    }

    fn target_ms(self) -> i64 {
        match self {
            Self::Turn => TURN_TARGET_MS,
            Self::DiscordRelay => DISCORD_RELAY_TARGET_MS,
        }
    }

    fn bucket_secs(self, window: LatencyWindow) -> i64 {
        match (self, window) {
            (Self::DiscordRelay, LatencyWindow::Week) => 6 * HOUR_SECS,
            _ => HOUR_SECS,
        }
    }

    fn window_end(self, now: DateTime<Utc>) -> DateTime<Utc> {
        match self {
            Self::Turn => {
                DateTime::from_timestamp(bucket_floor(now.timestamp(), HOUR_SECS), 0).unwrap_or(now)
            }
            Self::DiscordRelay => now,
        }
    }

    /// Sample query bindings are `$1` (window start), `$2` (window end),
    /// and `$3` (optional agent ID).
    fn bucket_sql(self) -> &'static str {
        match self {
            // `idx_turns_finished_at` bounds the scan of `turns.duration_ms`
            // to turns finished within the window.
            Self::Turn => latency_bucket_sql!(
                "SELECT finished_at AS at, duration_ms AS ms
                 FROM turns
                 WHERE finished_at >= $1 AND finished_at < $2
                   AND duration_ms >= 0
                   AND ($3::text IS NULL OR agent_id = $3)"
            ),

            // Stamped spans belong to the agent on their `turn_id`.

            // An unstamped span counts only unfiltered when there are no
            // candidate turns or the candidates belong to several agents.
            Self::DiscordRelay => latency_bucket_sql!(concat!(
                "SELECT e.created_at AS at,
                        (e.payload_json->>'turn_start_to_first_relay_ms')::double precision AS ms ",
                bridge_relay_rows_sql!(),
                " AND ($3::text IS NULL OR CASE
                     WHEN e.turn_id IS NOT NULL THEN EXISTS (
                         SELECT 1 FROM turns t
                         WHERE t.turn_id = e.turn_id AND t.agent_id = $3
                     )
                     ELSE ",
                legacy_relay_agent_sql!(),
                " = $3
                 END)"
            )),
        }
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct LatencyBucket {
    bucket_start: DateTime<Utc>,
    count: i64,
    p50_ms: Option<Number>,
    p95_ms: Option<Number>,
    max_ms: Option<i64>,
}

#[derive(Debug, Serialize)]
pub(crate) struct LatencyRangeResponse {
    window: &'static str,
    scope: &'static str,
    source: &'static str,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timezone: Option<&'static str>,
    agent_id: Option<String>,
    bucket_ms: i64,
    target_ms: i64,
    /// `discord_relay` only: legacy rows in the window no agent could be
    /// attributed; counted in unfiltered buckets, never in agent-filtered ones.
    unattributed_count: Option<i64>,
    buckets: Vec<LatencyBucket>,
}

fn bucket_floor(epoch_secs: i64, step: i64) -> i64 {
    (epoch_secs + KST_OFFSET_SECS).div_euclid(step) * step - KST_OFFSET_SECS
}

pub(crate) async fn load_latency_range(
    pool: &PgPool,
    window: LatencyWindow,
    scope: LatencyScope,
    agent_id: Option<String>,
    now: DateTime<Utc>,
) -> Result<LatencyRangeResponse, sqlx::Error> {
    load_latency_range_observed(pool, window, scope, agent_id, now, || async {}).await
}

/// Both reads share one `REPEATABLE READ` snapshot so a retention sweep that
/// commits in between (`between_reads`) cannot split one response.
pub(crate) async fn load_latency_range_observed<F, Fut>(
    pool: &PgPool,
    window: LatencyWindow,
    scope: LatencyScope,
    agent_id: Option<String>,
    now: DateTime<Utc>,
    between_reads: F,
) -> Result<LatencyRangeResponse, sqlx::Error>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let step = scope.bucket_secs(window);
    let end = scope.window_end(now);
    let start = end - chrono::Duration::seconds(window.span_secs());
    let first_bucket = bucket_floor(start.timestamp(), step);
    let count = (bucket_floor(end.timestamp(), step) - first_bucket) / step
        + i64::from(scope == LatencyScope::DiscordRelay);
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let rows = sqlx::query(scope.bucket_sql())
        .bind(start)
        .bind(end)
        .bind(agent_id.as_deref())
        .bind(KST_OFFSET_SECS)
        .bind(step)
        .fetch_all(&mut *tx)
        .await?;
    let mut by_bucket = HashMap::with_capacity(rows.len());
    for row in rows {
        let bucket: i64 = row.try_get("bucket_epoch")?;
        let percentile = |column: &str| -> Result<Option<Number>, sqlx::Error> {
            let value = row.try_get::<Option<f64>, _>(column)?;
            Ok(match scope {
                LatencyScope::Turn => value.and_then(Number::from_f64),
                LatencyScope::DiscordRelay => value.map(|ms| Number::from(ms.round() as i64)),
            })
        };
        let max_ms = match scope {
            LatencyScope::Turn => row.try_get("max_ms")?,
            LatencyScope::DiscordRelay => row
                .try_get::<Option<f64>, _>("max_ms")?
                .map(|value| value.round() as i64),
        };
        let samples: i64 = row.try_get("samples")?;
        by_bucket.insert(
            bucket,
            (samples, percentile("p50")?, percentile("p95")?, max_ms),
        );
    }
    between_reads().await;
    let unattributed_count = match scope {
        LatencyScope::Turn => None,
        LatencyScope::DiscordRelay => Some(
            sqlx::query_scalar::<_, i64>(UNATTRIBUTED_RELAY_SQL)
                .bind(start)
                .bind(end)
                .fetch_one(&mut *tx)
                .await?,
        ),
    };
    tx.commit().await?;
    let buckets = (0..count)
        .map(|index| {
            let epoch = first_bucket + index * step;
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
        scope: scope.label(),
        source: scope.source(),
        window_start: start,
        window_end: end,
        as_of: (scope == LatencyScope::Turn).then_some(now),
        timezone: (scope == LatencyScope::Turn).then_some(Seoul.name()),
        agent_id,
        bucket_ms: step * 1_000,
        target_ms: scope.target_ms(),
        unattributed_count,
        buckets,
    })
}

/// GET /api/telemetry/latency-range?window=24h|7d&agent_id=&scope=turn|discord_relay
/// Reuses the analytics 60s in-process cache and ETag revalidation.
pub async fn latency_range(
    State(state): State<AppState>,
    Query(params): Query<LatencyRangeQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(window) = LatencyWindow::parse(params.window.as_deref()) else {
        return analytics::analytics_error(
            StatusCode::BAD_REQUEST,
            "window must be 24h or 7d".to_string(),
        );
    };
    let Some(scope) = LatencyScope::parse(params.scope.as_deref()) else {
        return analytics::analytics_error(
            StatusCode::BAD_REQUEST,
            "scope must be turn or discord_relay".to_string(),
        );
    };
    let agent_id = params
        .agent_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let now = Utc::now();
    let completed_hour = (scope == LatencyScope::Turn).then(|| scope.window_end(now));
    let cache_key = serde_json::json!([
        "latency_range",
        window.label(),
        scope.label(),
        agent_id,
        completed_hour
    ])
    .to_string();
    if let Some(entry) = analytics::read_analytics_cache(&cache_key) {
        return analytics::build_analytics_response(&headers, &entry, "hit");
    }
    let Some(pool) = state.pg_pool_ref() else {
        return analytics::analytics_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "postgres pool unavailable".to_string(),
        );
    };
    match load_latency_range(pool, window, scope, agent_id, now).await {
        Ok(body) => analytics::cache_miss_response(&headers, cache_key, body),
        Err(error) => analytics::analytics_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("latency query failed: {error}"),
        ),
    }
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
    if let Some(entry) = analytics::read_analytics_cache(&cache_key) {
        return Ok(analytics::build_analytics_response(&headers, &entry, "hit"));
    }
    let body = agent_telemetry::load_time_split(
        require_db_pool(state.pg_pool_ref())?,
        agent_id,
        window.label(),
        Duration::seconds(window.span_secs()),
        window_end,
        as_of,
    )
    .await?;
    Ok(analytics::cache_miss_response(&headers, cache_key, body))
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
    if let Some(entry) = analytics::read_analytics_cache(&cache_key) {
        return Ok(analytics::build_analytics_response(&headers, &entry, "hit"));
    }
    let dates: Vec<NaiveDate> = (0..days)
        .rev()
        .map(|age| today - Duration::days(age))
        .collect();
    let end =
        today.and_time(NaiveTime::MIN).and_utc() + Duration::seconds(86_400 - KST_OFFSET_SECS);
    let body = agent_telemetry::load_tool_activity(
        require_db_pool(state.pg_pool_ref())?,
        agent_id,
        kind,
        dates,
        end,
        as_of,
    )
    .await?;
    Ok(analytics::cache_miss_response(&headers, cache_key, body))
}
