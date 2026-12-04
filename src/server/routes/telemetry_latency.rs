//! #8555 S1: `GET /api/telemetry/latency-range` — bucketed p50/p95/max latency
//! for the `pro/latency-range` dashboard kit.
//!
//! Sources: `turn` reads `turns.duration_ms` by `finished_at` range
//! (`idx_turns_finished_at`); `discord_relay` reads the
//! `bridge_latency_spans` rows of `observability_events` by `created_at`
//! range (`idx_observability_events_created_at`). Responses reuse the
//! analytics 60s in-process cache and ETag revalidation.

use std::collections::HashMap;

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

use super::{AppState, analytics};

/// Same target the agent overview uses for its timeline duration chart.
const TURN_TARGET_MS: i64 = 60_000;
/// Half of the watcher first-relay timeout (`watcher_latency::ATTACH_TIMEOUT`).
const DISCORD_RELAY_TARGET_MS: i64 = 30_000;
/// 6h buckets start at 00/06/12/18 KST, matching the dashboard's KST labels.
const KST_OFFSET_SECS: i64 = 9 * 3_600;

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

    /// 24h → hourly buckets; 7d → six-hour buckets (daily would flatten the
    /// intra-day shape, hourly would give the chart 168 points).
    fn bucket_secs(self) -> i64 {
        match self {
            Self::Day => 3_600,
            Self::Week => 6 * 3_600,
        }
    }

    fn span_secs(self) -> i64 {
        match self {
            Self::Day => 24 * 3_600,
            Self::Week => 7 * 24 * 3_600,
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
                percentile_cont(0.5) WITHIN GROUP (ORDER BY ms) AS p50,
                percentile_cont(0.95) WITHIN GROUP (ORDER BY ms) AS p95,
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

    /// Bucket query over this scope's samples. `$1` window start, `$2` window
    /// end (`now`), `$3` optional agent id. Relay samples are attributed to an
    /// agent through the turn that emitted them (`observability_events.turn_id`).
    /// Rows recorded before the turn id was stamped are attributed only when
    /// every turn that could have emitted them in that channel/thread belongs to
    /// one agent. The bridge emits at loop exit, before `finished_at` is
    /// persisted, so a candidate started before the row and finished within 60s
    /// before (event flush lag) to 10 min after it (the bound also keeps the
    /// lookup an `idx_turns_finished_at` range scan). Rows with no candidate or
    /// candidates from several agents stay unattributed and count only
    /// unfiltered.
    fn bucket_sql(self) -> &'static str {
        match self {
            Self::Turn => latency_bucket_sql!(
                "SELECT finished_at AS at, duration_ms::double precision AS ms
                 FROM turns
                 WHERE finished_at >= $1 AND finished_at <= $2
                   AND duration_ms IS NOT NULL AND duration_ms >= 0
                   AND ($3::text IS NULL OR agent_id = $3)"
            ),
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
    p50_ms: Option<i64>,
    p95_ms: Option<i64>,
    max_ms: Option<i64>,
}

#[derive(Debug, Serialize)]
pub(crate) struct LatencyRangeResponse {
    window: &'static str,
    scope: &'static str,
    source: &'static str,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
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
    let step = window.bucket_secs();
    let start = now - chrono::Duration::seconds(window.span_secs());
    let first_bucket = bucket_floor(start.timestamp(), step);
    let count = (bucket_floor(now.timestamp(), step) - first_bucket) / step + 1;
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let rows = sqlx::query(scope.bucket_sql())
        .bind(start)
        .bind(now)
        .bind(agent_id.as_deref())
        .bind(KST_OFFSET_SECS)
        .bind(step)
        .fetch_all(&mut *tx)
        .await?;
    let mut by_bucket = HashMap::with_capacity(rows.len());
    for row in rows {
        let bucket: i64 = row.try_get("bucket_epoch")?;
        let ms = |column: &str| -> Result<Option<i64>, sqlx::Error> {
            Ok(row
                .try_get::<Option<f64>, _>(column)?
                .map(|value| value.round() as i64))
        };
        let samples: i64 = row.try_get("samples")?;
        by_bucket.insert(bucket, (samples, ms("p50")?, ms("p95")?, ms("max_ms")?));
    }
    between_reads().await;
    let unattributed_count = match scope {
        LatencyScope::Turn => None,
        LatencyScope::DiscordRelay => Some(
            sqlx::query_scalar::<_, i64>(UNATTRIBUTED_RELAY_SQL)
                .bind(start)
                .bind(now)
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
        window_end: now,
        agent_id,
        bucket_ms: step * 1_000,
        target_ms: scope.target_ms(),
        unattributed_count,
        buckets,
    })
}

/// GET /api/telemetry/latency-range?window=24h|7d&agent_id=&scope=turn|discord_relay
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
    let cache_key =
        serde_json::json!(["latency_range", window.label(), scope.label(), agent_id]).to_string();
    if let Some(entry) = analytics::read_analytics_cache(&cache_key) {
        return analytics::build_analytics_response(&headers, &entry, "hit");
    }
    let Some(pool) = state.pg_pool_ref() else {
        return analytics::analytics_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "postgres pool unavailable".to_string(),
        );
    };
    match load_latency_range(pool, window, scope, agent_id, Utc::now()).await {
        Ok(body) => analytics::cache_miss_response(&headers, cache_key, body),
        Err(error) => analytics::analytics_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("latency query failed: {error}"),
        ),
    }
}
