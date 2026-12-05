use axum::{
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use chrono::{DateTime, DurationRound, FixedOffset, TimeDelta, Utc};
use chrono_tz::Asia::Seoul;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, QueryBuilder};

use super::{
    AppState, analytics_error, build_analytics_response, cache_miss_response, namespaced_key,
    read_analytics_cache,
};

#[derive(Deserialize)]
pub(in crate::server::routes) struct LatencyRangeQuery {
    scope: String,
    window: String,
    agent_id: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
struct HourBucket {
    bucket_start: DateTime<FixedOffset>,
    count: i64,
    p50_ms: Option<f64>,
    p95_ms: Option<f64>,
    max_ms: Option<i64>,
}

#[derive(Serialize)]
struct LatencyRange {
    metric: &'static str,
    window: String,
    agent_id: Option<String>,
    timezone: &'static str,
    as_of: DateTime<Utc>,
    target_ms: Option<i64>,
    buckets: Vec<HourBucket>,
}

/// GET /api/telemetry/latency-range uses the latest full Seoul hours, ending at the current hour.
pub(in crate::server::routes) async fn get(
    State(state): State<AppState>,
    query: Result<Query<LatencyRangeQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let LatencyRangeQuery {
        scope,
        window,
        agent_id,
    } = match query {
        Ok(Query(params)) => params,
        Err(error) => return analytics_error(error.status(), error.body_text()),
    };
    if scope != "turn" {
        return analytics_error(
            StatusCode::BAD_REQUEST,
            "unsupported latency scope; expected turn".to_owned(),
        );
    }
    let hours = match window.as_str() {
        "24h" => 24,
        "7d" => 168,
        _ => {
            return analytics_error(
                StatusCode::BAD_REQUEST,
                "unsupported latency window; expected 24h or 7d".to_owned(),
            );
        }
    };
    if agent_id.as_deref().is_some_and(|id| id.trim().is_empty()) {
        return analytics_error(
            StatusCode::BAD_REQUEST,
            "agent_id cannot be blank".to_owned(),
        );
    }
    let Some(pool) = state.pg_pool_ref() else {
        return analytics_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "postgres pool unavailable".to_owned(),
        );
    };
    let as_of = Utc::now();
    let end = as_of
        .with_timezone(&Seoul)
        .duration_trunc(TimeDelta::hours(1))
        .expect("current Seoul time can be truncated to the hour")
        .to_utc();
    let start = end - TimeDelta::hours(hours);

    let cache_key = namespaced_key(&format!(
        "latency_range|{scope}|{window}|{end}|{agent_id:?}"
    ));
    if let Some(entry) = read_analytics_cache(&cache_key) {
        return build_analytics_response(&headers, &entry, "hit");
    }

    match query_turn_buckets(pool, start, end, agent_id.as_deref()).await {
        Ok(buckets) => cache_miss_response(
            &headers,
            cache_key,
            LatencyRange {
                metric: "turn",
                window,
                agent_id,
                timezone: Seoul.name(),
                as_of,
                target_ms: None,
                buckets,
            },
        ),
        Err(error) => {
            tracing::error!(%error, "query turn latency range");
            analytics_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "turn latency range query failed".to_owned(),
            )
        }
    }
}

async fn query_turn_buckets(
    pool: &PgPool,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    agent_id: Option<&str>,
) -> Result<Vec<HourBucket>, sqlx::Error> {
    // Keep finished_at bare in WHERE so the existing range index is usable.
    let mut query = QueryBuilder::<Postgres>::new(
        "WITH samples_by_hour AS (
            SELECT date_trunc('hour', finished_at, 'Asia/Seoul') AS bucket_start,
                   count(*) AS count,
                   percentile_cont(0.50) WITHIN GROUP (ORDER BY duration_ms::double precision) AS p50_ms,
                   percentile_cont(0.95) WITHIN GROUP (ORDER BY duration_ms::double precision) AS p95_ms,
                   max(duration_ms) AS max_ms
            FROM turns
            WHERE finished_at >= ",
    );
    query
        .push_bind(start)
        .push(" AND finished_at < ")
        .push_bind(end)
        .push(" AND duration_ms >= 0");
    if let Some(agent_id) = agent_id {
        query.push(" AND agent_id = ").push_bind(agent_id);
    }
    query.push(
        " GROUP BY 1)
         SELECT hours.bucket_start, coalesce(samples.count, 0) AS count,
                samples.p50_ms, samples.p95_ms, samples.max_ms
         FROM generate_series($1, $2 - interval '1 hour', interval '1 hour') AS hours(bucket_start)
         LEFT JOIN samples_by_hour AS samples USING (bucket_start)
         ORDER BY hours.bucket_start",
    );
    let mut buckets = query.build_query_as::<HourBucket>().fetch_all(pool).await?;
    for bucket in &mut buckets {
        bucket.bucket_start = bucket.bucket_start.with_timezone(&Seoul).fixed_offset();
    }
    Ok(buckets)
}
