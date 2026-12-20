pub(super) mod ingest;

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration as StdDuration, Instant},
};

use super::AppState;
use crate::server::dto::analytics::AnalyticsErrorResponse;
use crate::services::analytics as analytics_service;

const ANALYTICS_CACHE_TTL: StdDuration = StdDuration::from_secs(60);
const ANALYTICS_CACHE_MAX_ENTRIES: usize = 4096;
#[derive(Clone)]
pub(super) struct CachedJson {
    cached_at: Instant,
    body: Value,
    etag: String,
}

fn analytics_response_cache() -> &'static Mutex<HashMap<String, CachedJson>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedJson>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn read_analytics_cache(key: &str) -> Option<CachedJson> {
    let cache = analytics_response_cache().lock().ok()?;
    let entry = cache.get(key)?.clone();
    if entry.cached_at.elapsed() > ANALYTICS_CACHE_TTL {
        return None;
    }
    Some(entry)
}

fn write_analytics_cache(key: String, body: Value) -> CachedJson {
    let etag = super::etag::json_etag(&body.to_string());
    let entry = CachedJson {
        cached_at: Instant::now(),
        body,
        etag,
    };
    if let Ok(mut cache) = analytics_response_cache().lock() {
        prune_expired_analytics_cache_entries(&mut cache);
        cache.insert(key, entry.clone());
    }
    entry
}

fn prune_expired_analytics_cache_entries(cache: &mut HashMap<String, CachedJson>) {
    cache.retain(|_, entry| entry.cached_at.elapsed() <= ANALYTICS_CACHE_TTL);
    if cache.len() <= ANALYTICS_CACHE_MAX_ENTRIES {
        return;
    }
    let mut by_age: Vec<(String, Instant)> = cache
        .iter()
        .map(|(k, v)| (k.clone(), v.cached_at))
        .collect();
    by_age.sort_by_key(|(_, t)| *t);
    let drop_count = cache.len() - ANALYTICS_CACHE_MAX_ENTRIES;
    for (key, _) in by_age.into_iter().take(drop_count) {
        cache.remove(&key);
    }
}

fn response_value<T: Serialize>(body: T) -> Value {
    serde_json::to_value(body).expect("analytics response DTO serializes")
}

fn json_response<T: Serialize>(status: StatusCode, body: T) -> (StatusCode, Json<Value>) {
    (status, Json(response_value(body)))
}

pub(super) fn build_analytics_response(
    request: &HeaderMap,
    entry: &CachedJson,
    cache_state: &'static str,
) -> Response {
    let mut response = super::etag::revalidate(request, &entry.etag, || {
        (StatusCode::OK, Json(entry.body.clone())).into_response()
    });
    let headers = response.headers_mut();
    headers.insert(
        "Cache-Control",
        HeaderValue::from_static("private, max-age=30, stale-while-revalidate=120"),
    );
    headers.insert("X-Analytics-Cache", HeaderValue::from_static(cache_state));
    response
}

pub(super) fn cache_miss_response<T: Serialize>(
    request: &HeaderMap,
    cache_key: String,
    body: T,
) -> Response {
    let entry = write_analytics_cache(cache_key, response_value(body));
    build_analytics_response(request, &entry, "miss")
}

pub(super) fn analytics_error(status: StatusCode, message: String) -> Response {
    json_response(status, AnalyticsErrorResponse { error: message }).into_response()
}

fn analytics_json_error(
    status: StatusCode,
    message: impl Into<String>,
) -> (StatusCode, Json<Value>) {
    json_response(
        status,
        AnalyticsErrorResponse {
            error: message.into(),
        },
    )
}

#[derive(Debug, Deserialize)]
pub struct AuditLogsQuery {
    limit: Option<i64>,
    #[serde(rename = "entityType", alias = "entity")]
    entity_type: Option<String>,
    #[serde(rename = "entityId")]
    entity_id: Option<String>,
    #[serde(rename = "agentId")]
    agent_id: Option<String>,
    since: Option<String>,
    actor: Option<String>,
}

/// GET /api/audit-logs
pub async fn audit_logs(
    State(state): State<AppState>,
    Query(params): Query<AuditLogsQuery>,
) -> (StatusCode, Json<Value>) {
    let since = match params
        .since
        .as_deref()
        .map(chrono::DateTime::parse_from_rfc3339)
        .transpose()
    {
        Ok(since) => since.map(|timestamp| timestamp.to_utc()),
        Err(_) => {
            return analytics_json_error(
                StatusCode::BAD_REQUEST,
                "since must be an RFC 3339 timestamp with a UTC offset",
            );
        }
    };
    let Some(pool) = state.pg_pool_ref() else {
        return analytics_json_error(StatusCode::SERVICE_UNAVAILABLE, "postgres pool unavailable");
    };

    match analytics_service::audit_logs_pg(
        pool,
        analytics_service::AuditLogsParams {
            limit: params.limit.unwrap_or(20),
            entity_type: params.entity_type.as_deref(),
            entity_id: params.entity_id.as_deref(),
            agent_id: params.agent_id.as_deref(),
            since,
            actor: params.actor.as_deref(),
        },
    )
    .await
    {
        Ok(body) => json_response(StatusCode::OK, body),
        Err(error) => {
            tracing::warn!(%error, "audit log query failed");
            analytics_json_error(StatusCode::INTERNAL_SERVER_ERROR, "audit log query failed")
        }
    }
}

/// GET /api/rate-limits
pub async fn rate_limits(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    let now = chrono::Utc::now().timestamp();
    let Some(pool) = state.pg_pool_ref() else {
        return analytics_json_error(StatusCode::SERVICE_UNAVAILABLE, "postgres pool unavailable");
    };

    let mut body = response_value(analytics_service::rate_limits_pg(pool, now).await);
    if let Some(channel) = params.get("channel_id").and_then(|id| id.parse().ok())
        && let Some((provider, profiles)) =
            crate::services::discord::org_schema::channel_launch_profiles(channel)
    {
        body["channel_profiles"] = response_value(HashMap::from([(provider.as_str(), profiles)]));
    }
    (StatusCode::OK, Json(body))
}
