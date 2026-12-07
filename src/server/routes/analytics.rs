use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use chrono_tz::Asia::Seoul;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration as StdDuration, Instant},
};

use super::{
    AppState,
    skill_usage_analytics::{collect_skill_usage_pg, query_skill_usage_matrix_pg},
    skills_api::sync_skills_from_disk_pg,
};
use crate::server::dto::analytics::AnalyticsErrorResponse;
use crate::services::analytics as analytics_service;

const ANALYTICS_CACHE_TTL: StdDuration = StdDuration::from_secs(60);
const ANALYTICS_CACHE_MAX_ENTRIES: usize = 4096;
/// #2049 Finding 10: prefix appended to every analytics cache key. Bumping
/// this constant invalidates every cached response across the process (useful
/// for emergency cache-busting without an explicit restart). When auth-aware
/// caching is wired in later, the per-caller identity hash will be folded
/// into the key alongside this prefix.
const ANALYTICS_CACHE_NAMESPACE: &str = "anon";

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

/// #2049 Finding 10: singleflight registry keyed by canonical cache key.
/// When N concurrent requests miss the cache for the same key, only the first
/// one queries Postgres while the rest await the shared async mutex and read
/// the freshly-written entry. Prevents thundering-herd PG bursts (e.g.
/// dashboard initial load with many widgets fetching the same endpoint).
fn analytics_singleflight() -> &'static Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>> {
    static GROUP: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    GROUP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn singleflight_handle(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut guard = analytics_singleflight()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if let Some(existing) = guard.get(key) {
        existing.clone()
    } else {
        let handle = Arc::new(tokio::sync::Mutex::new(()));
        guard.insert(key.to_string(), handle.clone());
        handle
    }
}

/// #2049 Finding 10: namespace every cache key so future auth/role
/// differentiation (e.g. a role-specific endpoint variant) cannot collide
/// with the anonymous shared cache. The namespace prefix lives in the key
/// itself so the cache HashMap remains a single global structure.
fn namespaced_key(base: &str) -> String {
    format!("{}|{}", ANALYTICS_CACHE_NAMESPACE, base)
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

#[derive(Debug, Default, Deserialize)]
pub struct AnalyticsQuery {
    pub provider: Option<String>,
    #[serde(rename = "channelId")]
    pub channel_id: Option<String>,
    #[serde(rename = "eventType")]
    pub event_type: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct InvariantsQuery {
    pub provider: Option<String>,
    #[serde(rename = "channelId")]
    pub channel_id: Option<String>,
    pub invariant: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ObservabilityQuery {
    #[serde(rename = "recentLimit")]
    pub recent_limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct PolicyHooksQuery {
    #[serde(rename = "policyName")]
    pub policy_name: Option<String>,
    #[serde(rename = "hookName")]
    pub hook_name: Option<String>,
    #[serde(rename = "lastMinutes")]
    pub last_minutes: Option<i64>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct HeatmapQuery {
    date: Option<String>,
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

#[derive(Debug, Deserialize)]
pub struct SkillsTrendQuery {
    days: Option<i64>,
    group_by: Option<String>,
}

/// GET /api/analytics
pub async fn analytics(
    State(state): State<AppState>,
    Query(params): Query<AnalyticsQuery>,
    headers: HeaderMap,
) -> Response {
    let filters = crate::services::observability::AnalyticsFilters {
        provider: params.provider.clone(),
        channel_id: params.channel_id.clone(),
        event_type: params.event_type.clone(),
        event_limit: params.limit.unwrap_or(100),
        counter_limit: 200,
    };
    // #2049 Finding 10: namespace the cache key so future per-caller variants
    // cannot collide with the shared cache, and route the miss path through
    // the singleflight guard below.
    let cache_key = namespaced_key(&format!(
        "analytics|{}|{}|{}|{}",
        filters.provider.as_deref().unwrap_or(""),
        filters.channel_id.as_deref().unwrap_or(""),
        filters.event_type.as_deref().unwrap_or(""),
        filters.event_limit,
    ));
    if let Some(entry) = read_analytics_cache(&cache_key) {
        return build_analytics_response(&headers, &entry, "hit");
    }

    let Some(pool) = state.pg_pool_ref() else {
        return analytics_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "postgres pool unavailable".to_string(),
        );
    };
    // #2049 Finding 10: singleflight — N concurrent miss callers serialize on
    // this async mutex, so only the first one queries PG; the rest re-check
    // the cache and serve the freshly-cached entry.
    let flight = singleflight_handle(&cache_key);
    let _guard = flight.lock().await;
    if let Some(entry) = read_analytics_cache(&cache_key) {
        return build_analytics_response(&headers, &entry, "hit");
    }
    match analytics_service::query_analytics_pg(pool, &filters).await {
        Ok(body) => cache_miss_response(&headers, cache_key, body),
        Err(error) => analytics_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("query analytics: {error}"),
        ),
    }
}

/// GET /api/analytics/observability
pub async fn observability(Query(params): Query<ObservabilityQuery>) -> (StatusCode, Json<Value>) {
    json_response(
        StatusCode::OK,
        analytics_service::observability_response(params.recent_limit.unwrap_or(100)),
    )
}

/// GET /api/analytics/policy-hooks
pub async fn policy_hooks(Query(params): Query<PolicyHooksQuery>) -> (StatusCode, Json<Value>) {
    json_response(
        StatusCode::OK,
        analytics_service::policy_hooks_response(analytics_service::PolicyHooksParams {
            policy_name: params.policy_name,
            hook_name: params.hook_name,
            last_minutes: params.last_minutes,
            limit: params.limit.unwrap_or(200).min(2000),
        }),
    )
}

/// GET /api/analytics/invariants
pub async fn invariants(
    State(state): State<AppState>,
    Query(params): Query<InvariantsQuery>,
    headers: HeaderMap,
) -> Response {
    let filters = crate::services::observability::InvariantAnalyticsFilters {
        provider: params.provider.clone(),
        channel_id: params.channel_id.clone(),
        invariant: params.invariant.clone(),
        limit: params.limit.unwrap_or(50),
    };
    let cache_key = format!(
        "invariants|{}|{}|{}|{}",
        filters.provider.as_deref().unwrap_or(""),
        filters.channel_id.as_deref().unwrap_or(""),
        filters.invariant.as_deref().unwrap_or(""),
        filters.limit,
    );
    if let Some(entry) = read_analytics_cache(&cache_key) {
        return build_analytics_response(&headers, &entry, "hit");
    }

    let Some(pool) = state.pg_pool_ref() else {
        return analytics_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "postgres pool unavailable".to_string(),
        );
    };
    match analytics_service::query_invariants_pg(pool, &filters).await {
        Ok(body) => cache_miss_response(&headers, cache_key, body),
        Err(error) => analytics_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("query invariant analytics: {error}"),
        ),
    }
}

/// GET /api/activity-heatmap?date=2026-03-19
pub async fn activity_heatmap(
    State(state): State<AppState>,
    Query(params): Query<HeatmapQuery>,
    headers: HeaderMap,
) -> Response {
    let date = params
        .date
        .unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string());
    let cache_key = format!("activity_heatmap|{}", date);
    if let Some(entry) = read_analytics_cache(&cache_key) {
        return build_analytics_response(&headers, &entry, "hit");
    }

    let Some(pool) = state.pg_pool_ref() else {
        return analytics_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "postgres pool unavailable".to_string(),
        );
    };
    match analytics_service::activity_heatmap_pg(pool, date).await {
        Ok(body) => cache_miss_response(&headers, cache_key, body),
        Err(error) => analytics_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("query activity heatmap: {error}"),
        ),
    }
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

/// GET /api/machine-status
pub async fn machine_status(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    json_response(
        StatusCode::OK,
        analytics_service::machine_status(state.pg_pool_ref()).await,
    )
}

/// GET /api/rate-limits
pub async fn rate_limits(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    let now = chrono::Utc::now().timestamp();
    let Some(pool) = state.pg_pool_ref() else {
        return analytics_json_error(StatusCode::SERVICE_UNAVAILABLE, "postgres pool unavailable");
    };

    json_response(
        StatusCode::OK,
        analytics_service::rate_limits_pg(pool, now).await,
    )
}

/// GET /api/skills-trend?days=30[&group_by=skill]
pub async fn skills_trend(
    State(state): State<AppState>,
    Query(params): Query<SkillsTrendQuery>,
    headers: HeaderMap,
) -> Response {
    let days = params.days.unwrap_or(30).clamp(1, 90);
    let by_skill = params.group_by.as_deref() == Some("skill");
    let today = Utc::now().with_timezone(&Seoul).date_naive();
    let mode = if by_skill { "skill" } else { "total" };
    let cache_key = namespaced_key(&format!("skills_trend|{mode}|{days}|{today}"));
    if let Some(entry) = read_analytics_cache(&cache_key) {
        return build_analytics_response(&headers, &entry, "hit");
    }

    let Some(pool) = state.pg_pool_ref() else {
        return analytics_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "postgres pool unavailable".to_string(),
        );
    };

    if by_skill {
        return match query_skill_usage_matrix_pg(pool, days, today).await {
            Ok(body) => cache_miss_response(&headers, cache_key, body),
            Err(error) => analytics_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("usage query failed: {error}"),
            ),
        };
    }

    if let Err(error) = sync_skills_from_disk_pg(pool).await {
        return analytics_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("skill sync failed: {error}"),
        );
    }
    let usage = match collect_skill_usage_pg(pool, Some(days)).await {
        Ok(data) => data,
        Err(error) => {
            return analytics_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("usage query failed: {error}"),
            );
        }
    };

    cache_miss_response(
        &headers,
        cache_key,
        analytics_service::skills_trend_from_days(usage.into_iter().map(|record| record.day)),
    )
}
