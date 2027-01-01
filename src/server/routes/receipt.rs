use axum::{
    extract::State,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{Datelike, Local, TimeZone};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{
    Arc, LazyLock, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration as StdDuration, Instant};

use super::{
    AppState,
    respond::{self, Reply, ok},
};
use crate::error::{AppError, AppResult};
use crate::receipt::{self, ReceiptData, TokenAnalyticsData, TokenAnalyticsPeriodSpec};
use crate::server::single_flight::KeyedLocks;

type UtcTime = chrono::DateTime<chrono::Utc>;

#[derive(Debug, Deserialize)]
pub struct ReceiptQuery {
    period: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TokenAnalyticsQuery {
    period: Option<String>,
    fresh: Option<String>,
}

const CACHE_TTL: StdDuration = StdDuration::from_secs(10 * 60);

struct Cached<T, V> {
    cached_at: Instant,
    version: V,
    data: Arc<T>,
}

impl<T, V> Cached<T, V> {
    fn new(version: V, data: Arc<T>) -> Self {
        Self {
            cached_at: Instant::now(),
            version,
            data,
        }
    }

    fn read(&self) -> (Arc<T>, bool) {
        (
            Arc::clone(&self.data),
            self.cached_at.elapsed() <= CACHE_TTL,
        )
    }
}

type CachedAnalytics = Cached<TokenAnalyticsData, u64>;
type CachedReceipt = Cached<ReceiptData, i64>;

#[derive(Default)]
struct AnalyticsCache {
    local: HashMap<String, CachedAnalytics>,
    combined: HashMap<String, Cached<TokenAnalyticsData, NodeSet>>,
}

static TOKEN_ANALYTICS_CACHE: LazyLock<Mutex<AnalyticsCache>> = LazyLock::new(Default::default);
static TOKEN_ANALYTICS_REFRESH_GENERATION: AtomicU64 = AtomicU64::new(0);

static TOKEN_ANALYTICS_COLLECT_LOCKS: LazyLock<KeyedLocks> = LazyLock::new(KeyedLocks::default);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheState {
    Hit,
    Stale,
    Miss,
    Bypass,
}

impl CacheState {
    fn as_header_value(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Stale => "stale",
            Self::Miss => "miss",
            Self::Bypass => "bypass",
        }
    }
}

pub(crate) struct TokenAnalyticsCacheResult {
    pub(crate) data: Arc<TokenAnalyticsData>,
    pub(crate) cache_state: CacheState,
}

fn read_cached_token_analytics(
    period: &str,
    after: Option<u64>,
) -> Option<(Arc<TokenAnalyticsData>, bool)> {
    let cache = TOKEN_ANALYTICS_CACHE.lock().ok()?;
    let entry = cache.local.get(period)?;
    if after.is_some_and(|generation| entry.version <= generation) {
        return None;
    }
    Some(entry.read())
}

fn cached_token_analytics_refresh_generation(period: &str) -> u64 {
    TOKEN_ANALYTICS_CACHE
        .lock()
        .ok()
        .and_then(|cache| cache.local.get(period).map(|entry| entry.version))
        .unwrap_or(0)
}

fn write_cached_token_analytics(period: &str, data: Arc<TokenAnalyticsData>, refreshed: bool) {
    if let Ok(mut cache) = TOKEN_ANALYTICS_CACHE.lock() {
        let refresh_generation = if refreshed {
            TOKEN_ANALYTICS_REFRESH_GENERATION.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            0
        };
        cache
            .local
            .insert(period.to_string(), Cached::new(refresh_generation, data));
    }
}

fn scan_token_analytics(
    start: UtcTime,
    now: UtcTime,
    label: String,
    period: String,
) -> TokenAnalyticsData {
    receipt::collect_token_analytics(start, now, &label, &period)
}

async fn collect_token_analytics_with_lock_using(
    period_id: &str,
    days: i64,
    label: &str,
    now: UtcTime,
    bypass_cache: bool,
    collect: impl FnOnce(UtcTime, UtcTime, String, String) -> TokenAnalyticsData + Send + 'static,
) -> Option<TokenAnalyticsCacheResult> {
    let stale = if bypass_cache {
        None
    } else {
        match read_cached_token_analytics(period_id, None) {
            Some((data, true)) => {
                return Some(TokenAnalyticsCacheResult {
                    data,
                    cache_state: CacheState::Hit,
                });
            }
            entry => entry.map(|(data, _)| data),
        }
    };
    let refresh_generation_before_wait =
        bypass_cache.then(|| cached_token_analytics_refresh_generation(period_id));
    let work = collect_token_analytics_under_lock(
        period_id.to_string(),
        days,
        label.to_string(),
        now,
        refresh_generation_before_wait,
        collect,
    );
    if let Some(data) = stale {
        TOKEN_ANALYTICS_COLLECT_LOCKS.spawn_if_idle(period_id, async move {
            work.await;
        });
        return Some(TokenAnalyticsCacheResult {
            data,
            cache_state: CacheState::Stale,
        });
    }
    match TOKEN_ANALYTICS_COLLECT_LOCKS
        .run_detached(period_id, work)
        .await
    {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(period = period_id, error = %error, "token-analytics collect task failed");
            None
        }
    }
}

fn token_analytics_period_start(now: UtcTime, days: i64) -> UtcTime {
    let local_now = now.with_timezone(&Local);
    let start_date = local_now.date_naive() - chrono::Duration::days(days.saturating_sub(1));
    local_midnight(start_date, now, days)
}

fn local_midnight(date: chrono::NaiveDate, now: UtcTime, fallback_days: i64) -> UtcTime {
    Local
        .from_local_datetime(&date.and_hms_opt(0, 0, 0).unwrap())
        .single()
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_else(|| now - chrono::Duration::days(fallback_days))
}

async fn collect_token_analytics_under_lock(
    period_id: String,
    days: i64,
    label: String,
    now: UtcTime,
    refresh_generation_before_wait: Option<u64>,
    collect: impl FnOnce(UtcTime, UtcTime, String, String) -> TokenAnalyticsData + Send + 'static,
) -> Option<TokenAnalyticsCacheResult> {
    let bypass_cache = refresh_generation_before_wait.is_some();
    if let Some((data, true)) =
        read_cached_token_analytics(&period_id, refresh_generation_before_wait)
    {
        return Some(TokenAnalyticsCacheResult {
            data,
            cache_state: if bypass_cache {
                CacheState::Bypass
            } else {
                CacheState::Hit
            },
        });
    }

    let start = token_analytics_period_start(now, days);
    let period_owned = period_id.clone();
    let data =
        match tokio::task::spawn_blocking(move || collect(start, now, label, period_owned)).await {
            Ok(data) => Arc::new(data),
            Err(error) => {
                tracing::warn!(period = %period_id, error = %error, "token-analytics scan failed");
                return None;
            }
        };
    write_cached_token_analytics(&period_id, Arc::clone(&data), bypass_cache);
    Some(TokenAnalyticsCacheResult {
        data,
        cache_state: if bypass_cache {
            CacheState::Bypass
        } else {
            CacheState::Miss
        },
    })
}

pub(crate) fn spawn_token_analytics_cache_prewarm() {
    tokio::spawn(async {
        tokio::time::sleep(StdDuration::from_secs(2)).await;
        prewarm_token_analytics_cache().await;
    });
}

pub async fn prewarm_token_analytics_cache() {
    prewarm_token_analytics_cache_with(
        &TOKEN_ANALYTICS_PERIODS,
        chrono::Utc::now(),
        receipt::collect_token_analytics_batch,
    )
    .await;
}

const TOKEN_ANALYTICS_DEFAULT_PERIOD: (&str, i64, &str) = ("30d", 30, "Last 30 Days");
const TOKEN_ANALYTICS_PERIODS: [(&str, i64, &str); 3] = [
    ("7d", 7, "Last 7 Days"),
    TOKEN_ANALYTICS_DEFAULT_PERIOD,
    ("90d", 90, "Last 90 Days"),
];

async fn prewarm_token_analytics_cache_with(
    periods: &[(&str, i64, &str)],
    now: UtcTime,
    collect: impl FnOnce(&[TokenAnalyticsPeriodSpec<'_>], UtcTime) -> Vec<TokenAnalyticsData>
    + Send
    + 'static,
) {
    let locks: Vec<_> = periods
        .iter()
        .map(|(period, _, _)| TOKEN_ANALYTICS_COLLECT_LOCKS.lock_for(period))
        .collect();
    let mut guards = Vec::with_capacity(locks.len());
    for lock in &locks {
        guards.push(lock.lock().await);
    }

    let missing: Vec<(String, String, UtcTime)> = periods
        .iter()
        .filter(|(period, _, _)| {
            !matches!(read_cached_token_analytics(period, None), Some((_, true)))
        })
        .map(|(period, days, label)| {
            (
                (*period).to_string(),
                (*label).to_string(),
                token_analytics_period_start(now, *days),
            )
        })
        .collect();

    if missing.is_empty() {
        return;
    }

    let started = Instant::now();
    let results = match tokio::task::spawn_blocking(move || {
        let specs: Vec<TokenAnalyticsPeriodSpec<'_>> = missing
            .iter()
            .map(|(period, label, start)| TokenAnalyticsPeriodSpec {
                period: period.as_str(),
                period_label: label.as_str(),
                start: *start,
            })
            .collect();
        collect(&specs, now)
    })
    .await
    {
        Ok(results) => results,
        Err(error) => {
            tracing::warn!(error = %error, "token-analytics prewarm failed");
            return;
        }
    };

    let elapsed_ms = started.elapsed().as_millis();
    for data in results {
        let period = data.period.clone();
        write_cached_token_analytics(&period, Arc::new(data), false);
        tracing::info!(
            period = %period,
            elapsed_ms,
            cache_state = CacheState::Miss.as_header_value(),
            "token-analytics prewarm done"
        );
    }
    drop(guards);
}

static RECEIPT_CACHE: LazyLock<Mutex<HashMap<&'static str, CachedReceipt>>> =
    LazyLock::new(Default::default);
static RECEIPT_COLLECT_LOCKS: LazyLock<KeyedLocks> = LazyLock::new(KeyedLocks::default);

fn receipt_window(start: UtcTime) -> i64 {
    start.timestamp().div_euclid(60)
}

fn read_cached_receipt(period_id: &str, window: i64) -> Option<(Arc<ReceiptData>, bool)> {
    let cache = RECEIPT_CACHE.lock().ok()?;
    let entry = cache
        .get(period_id)
        .filter(|entry| entry.version == window)?;
    Some(entry.read())
}

fn write_cached_receipt(period_id: &'static str, window: i64, data: Arc<ReceiptData>) {
    if let Ok(mut cache) = RECEIPT_CACHE.lock() {
        cache.insert(period_id, Cached::new(window, data));
    }
}

async fn cached_or_collect_receipt_using(
    period_id: &'static str,
    start: UtcTime,
    now: UtcTime,
    label: &'static str,
    collect: impl FnOnce(UtcTime, UtcTime, &str) -> ReceiptData + Send + 'static,
) -> Result<(Arc<ReceiptData>, CacheState), String> {
    let window = receipt_window(start);
    let lock_key = format!("{period_id}@{window}");
    let work = async move {
        if let Some((cached, true)) = read_cached_receipt(period_id, window) {
            return Ok((cached, CacheState::Hit));
        }
        let started = Instant::now();
        let data = tokio::task::spawn_blocking(move || collect(start, now, label))
            .await
            .map_err(|error| format!("collection failed: {error}"))?;
        tracing::info!(
            period = period_id,
            start = %start,
            elapsed_ms = started.elapsed().as_millis(),
            "receipt collected"
        );
        let data = Arc::new(data);
        write_cached_receipt(period_id, window, Arc::clone(&data));
        Ok((data, CacheState::Miss))
    };
    match read_cached_receipt(period_id, window) {
        Some((cached, true)) => Ok((cached, CacheState::Hit)),
        Some((cached, false)) => {
            RECEIPT_COLLECT_LOCKS.spawn_if_idle(&lock_key, async move {
                if let Err(error) = work.await {
                    tracing::warn!(period = period_id, %error, "receipt refresh failed");
                }
            });
            Ok((cached, CacheState::Stale))
        }
        None => RECEIPT_COLLECT_LOCKS
            .run_detached(&lock_key, work)
            .await
            .map_err(|error| format!("collection failed: {error}"))?,
    }
}

pub async fn get_receipt(
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<ReceiptQuery>,
) -> AppResult<Reply> {
    let period = params.period.as_deref().unwrap_or("month");
    let now = chrono::Utc::now();
    let local_now = now.with_timezone(&Local);

    let (period_id, start, label) = match period {
        "today" => (
            "today",
            local_midnight(local_now.date_naive(), now, 1),
            "Today",
        ),
        "week" => {
            let days_since_mon = local_now.weekday().num_days_from_monday();
            let monday = local_now.date_naive() - chrono::Duration::days(days_since_mon as i64);
            ("week", local_midnight(monday, now, 7), "This Week")
        }
        "month" => {
            let first = local_now.date_naive().with_day(1).unwrap();
            ("month", local_midnight(first, now, 30), "This Month")
        }
        "ratelimit" => {
            let ws = match state.pg_pool.as_ref() {
                Some(pool) => receipt::ratelimit_window_start_pg(pool).await,
                None => None,
            };
            (
                "ratelimit",
                ws.unwrap_or_else(|| now - chrono::Duration::days(7)),
                "Rate Limit Window",
            )
        }
        "all" => (
            "all",
            chrono::DateTime::from_timestamp(0, 0).unwrap_or(now - chrono::Duration::days(3650)),
            "All Time",
        ),
        _ => ("default", now - chrono::Duration::days(30), "Last 30 Days"),
    };

    let started = Instant::now();
    let (data, cache_state) =
        cached_or_collect_receipt_using(period_id, start, now, label, receipt::collect)
            .await
            .map_err(AppError::internal)?;
    tracing::info!(
        period = period_id,
        cache_state = cache_state.as_header_value(),
        elapsed_ms = started.elapsed().as_millis(),
        "receipt responded"
    );

    Ok(ok(json!(data.as_ref())))
}

pub async fn get_token_analytics(
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<TokenAnalyticsQuery>,
    headers: axum::http::HeaderMap,
) -> Response {
    let started = Instant::now();
    let local_id = state.cluster_instance_id.as_deref();
    if let Err(refused) =
        crate::services::session_forwarding::enforce_receiver_fence(&headers, local_id, local_id)
    {
        return refused.into_response();
    }
    let period = params.period.as_deref().unwrap_or("30d");
    let bypass_cache = parse_token_analytics_fresh_param(params.fresh.as_deref());
    let now = chrono::Utc::now();

    let (period_id, days, label) = TOKEN_ANALYTICS_PERIODS
        .into_iter()
        .find(|(id, _, _)| *id == period)
        .unwrap_or(TOKEN_ANALYTICS_DEFAULT_PERIOD);

    let result = match collect_token_analytics_with_lock_using(
        period_id,
        days,
        label,
        now,
        bypass_cache,
        scan_token_analytics,
    )
    .await
    {
        Some(result) => result,
        None => {
            let elapsed_ms = started.elapsed().as_millis();
            tracing::warn!(period = period_id, elapsed_ms, "token-analytics failed");
            return respond::error(StatusCode::INTERNAL_SERVER_ERROR, "collection failed")
                .into_response();
        }
    };

    let result = statistics(&state, &headers, period_id, result, bypass_cache).await;
    let elapsed_ms = started.elapsed().as_millis();
    tracing::info!(
        period = period_id,
        elapsed_ms,
        cache_state = result.cache_state.as_header_value(),
        "token-analytics responded"
    );

    build_token_analytics_response(
        &result.data,
        period_id,
        elapsed_ms,
        result.cache_state.as_header_value(),
    )
}

#[derive(PartialEq, Eq)]
struct NodeSet {
    host: Option<String>,
    members: std::collections::BTreeMap<String, (String, bool)>,
}

async fn statistics(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    period: &str,
    local: TokenAnalyticsCacheResult,
    fresh: bool,
) -> TokenAnalyticsCacheResult {
    use crate::receipt::AnalyticsComputers;
    use crate::services::session_forwarding::{
        ForwardCallerContext, ForwardResolution, forward_json_response, is_forwarded_request,
        resolve_forward_target, trusted_request,
    };
    let host = state.cluster_instance_id.clone();
    let tz = Local::now().offset().to_string();
    let local_only = || {
        let mut data = local.data.as_ref().clone();
        data.computers = Some(AnalyticsComputers {
            included: 1,
            total: 1,
            missing: vec![],
            timezones: vec![tz.clone()],
        });
        TokenAnalyticsCacheResult {
            data: Arc::new(data),
            cache_state: local.cache_state,
        }
    };
    if is_forwarded_request(headers) || !state.config.cluster.enabled {
        return local_only();
    }
    let mut members = state
        .config
        .cluster
        .nodes
        .keys()
        .map(|id| (id.clone(), (id.clone(), false)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let pool = state.pg_pool_ref();
    if let Some(pool) = pool
        && let Ok(nodes) = crate::services::cluster::node_registry::list_worker_nodes(
            pool,
            state.config.cluster.lease_ttl_secs,
        )
        .await
    {
        for node in nodes {
            if let Some(id) = node["instance_id"].as_str() {
                members.insert(
                    id.to_owned(),
                    (
                        node["hostname"].as_str().unwrap_or(id).to_owned(),
                        node["status"] == "online",
                    ),
                );
            }
        }
    }
    if let Some(id) = host.as_ref() {
        members.remove(id);
    }
    if members.is_empty() {
        return local_only();
    }
    let nodes = NodeSet { host, members };
    let lock = TOKEN_ANALYTICS_COLLECT_LOCKS.lock_for(&format!("cluster:{period}"));
    let _guard = lock.lock().await;
    if !fresh
        && let Some(data) = TOKEN_ANALYTICS_CACHE.lock().ok().and_then(|m| {
            let v = m.combined.get(period)?;
            let partial = !v.data.computers.as_ref()?.missing.is_empty();
            let ttl = if partial {
                StdDuration::from_secs(60)
            } else {
                CACHE_TTL
            };
            (v.version == nodes && v.cached_at.elapsed() < ttl).then(|| v.data.clone())
        })
    {
        return TokenAnalyticsCacheResult {
            data,
            cache_state: CacheState::Hit,
        };
    }
    let context = ForwardCallerContext::from(state);
    let mut other = Vec::new();
    let mut missing = Vec::new();
    let mut timezones = std::collections::BTreeSet::from([tz.clone()]);
    let responses = futures::future::join_all(nodes.members.iter().map(|(id, (name, online))| {
        let ctx = &context;
        async move {
            let read = async |fresh: bool| {
                if !*online {
                    return None;
                }
                let ForwardResolution::Forward(target) =
                    resolve_forward_target(ctx, Some(id), pool?).await
                else {
                    return None;
                };
                let mut req =
                    trusted_request(ctx, &target, reqwest::Method::GET, "/api/token-analytics")
                        .ok()?
                        .query(&[("period", period)]);
                if fresh {
                    req = req.query(&[("fresh", "1")]);
                }
                let (status, axum::Json(body)) =
                    forward_json_response(req, "token analytics", &target).await;
                if !status.is_success() {
                    return None;
                }
                let data: TokenAnalyticsData = serde_json::from_value(body).ok()?;
                let coverage = data.computers.as_ref()?;
                (data.period == period
                    && coverage.included == 1
                    && coverage.total == 1
                    && coverage.timezones.len() == 1)
                    .then_some(data)
            };
            let limit = StdDuration::from_secs(3);
            let first = tokio::time::timeout(limit, read(fresh)).await;
            let late = fresh && first.is_err();
            let data = if late {
                tokio::time::timeout(limit, read(false)).await
            } else {
                first
            };
            (name, data.ok().flatten(), late)
        }
    }))
    .await;
    let mut stale = local.cache_state == CacheState::Stale;
    for (name, data, late) in responses {
        stale |= late;
        if let Some(node) = data {
            stale |= chrono::DateTime::parse_from_rfc3339(&node.generated_at).is_ok_and(|at| {
                let age = chrono::Utc::now().signed_duration_since(at);
                age.to_std().is_ok_and(|age| age > CACHE_TTL)
            });
            if let Some(coverage) = &node.computers {
                timezones.extend(coverage.timezones.iter().cloned());
            }
            other.push(node);
        } else {
            missing.push(name.clone());
        }
    }
    let included = other.len() + 1;
    let mut data = receipt::merge_token_analytics(local.data.as_ref().clone(), other);
    data.computers = Some(AnalyticsComputers {
        included,
        total: included + missing.len(),
        missing,
        timezones: timezones.into_iter().collect(),
    });
    let data = Arc::new(data);
    if let Ok(mut m) = TOKEN_ANALYTICS_CACHE.lock() {
        if stale {
            m.combined.remove(period);
        } else {
            m.combined
                .insert(period.to_owned(), Cached::new(nodes, data.clone()));
        }
    }
    TokenAnalyticsCacheResult {
        data,
        cache_state: if stale {
            CacheState::Stale
        } else if fresh {
            CacheState::Bypass
        } else {
            CacheState::Miss
        },
    }
}

fn build_token_analytics_response(
    data: &TokenAnalyticsData,
    period_id: &str,
    elapsed_ms: u128,
    cache_state: &'static str,
) -> Response {
    let mut response = ok(json!(data)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        "Cache-Control",
        if data
            .computers
            .as_ref()
            .is_some_and(|c| !c.missing.is_empty())
        {
            HeaderValue::from_static("private, max-age=15")
        } else {
            HeaderValue::from_static("private, max-age=15, stale-while-revalidate=300")
        },
    );
    if let Ok(value) = HeaderValue::from_str(period_id) {
        headers.insert("X-Token-Analytics-Period", value);
    }
    if let Ok(value) = HeaderValue::from_str(&elapsed_ms.to_string()) {
        headers.insert("X-Response-Time-Ms", value);
    }
    headers.insert(
        "X-Token-Analytics-Cache",
        HeaderValue::from_static(cache_state),
    );
    response
}

fn parse_token_analytics_fresh_param(value: Option<&str>) -> bool {
    matches!(
        value
            .map(str::trim)
            .map(|value| value.to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "y" | "on")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::receipt::{ReceiptData, ReceiptStats, TokenAnalyticsData, TokenAnalyticsSummary};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_PERIOD_SUFFIX: AtomicUsize = AtomicUsize::new(0);

    fn empty_receipt_data(label: &str) -> ReceiptData {
        ReceiptData {
            period_label: label.to_string(),
            period_start: "2026-01-01T00:00:00Z".to_string(),
            period_end: "2026-01-01T00:00:00Z".to_string(),
            generated_at: "2026-01-01T00:00:00Z".to_string(),
            models: Vec::new(),
            subtotal: 0.0,
            cache_discount: 0.0,
            total: 0.0,
            stats: ReceiptStats {
                total_messages: 0,
                total_sessions: 0,
            },
            providers: Vec::new(),
            agents: Vec::new(),
        }
    }

    fn empty_token_analytics_data(period: &str) -> TokenAnalyticsData {
        TokenAnalyticsData {
            computers: None,
            period: period.to_string(),
            period_label: "Test Period".to_string(),
            days: 1,
            generated_at: "2026-01-01T00:00:00Z".to_string(),
            summary: TokenAnalyticsSummary {
                total_tokens: 0,
                total_cost: 0.0,
                cache_discount: 0.0,
                total_messages: 0,
                total_sessions: 0,
                active_days: 0,
                average_daily_tokens: 0,
                peak_day: None,
            },
            receipt: empty_receipt_data("Test Period"),
            daily: Vec::new(),
            heatmap: Vec::new(),
        }
    }

    async fn spawn_blocked_token_analytics_miss(
        period: &str,
        collect_count: &Arc<AtomicUsize>,
    ) -> (
        tokio::task::JoinHandle<Option<TokenAnalyticsCacheResult>>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let count = Arc::clone(collect_count);
        let period = period.to_string();
        let handle = tokio::spawn(async move {
            collect_token_analytics_with_lock_using(
                &period,
                1,
                "Test Period",
                chrono::Utc::now(),
                false,
                move |_start, _now, _label, period| {
                    count.fetch_add(1, Ordering::SeqCst);
                    let _ = started_tx.send(());
                    let _ = release_rx.recv();
                    empty_token_analytics_data(&period)
                },
            )
            .await
        });
        started_rx.await.expect("collect started");
        (handle, release_tx)
    }

    #[tokio::test]
    async fn request_arriving_during_an_aborted_scan_reuses_it() {
        let suffix = TEST_PERIOD_SUFFIX.fetch_add(1, Ordering::SeqCst);
        let period = format!("test-abort-then-wait-{suffix}");
        let collect_count = Arc::new(AtomicUsize::new(0));

        let (first, release) = spawn_blocked_token_analytics_miss(&period, &collect_count).await;
        first.abort();
        assert!(matches!(first.await, Err(error) if error.is_cancelled()));

        let second_count = Arc::clone(&collect_count);
        let second_period = period.clone();
        let second = async move {
            collect_token_analytics_with_lock_using(
                &second_period,
                1,
                "Test Period",
                chrono::Utc::now(),
                false,
                move |_start, _now, _label, period| {
                    second_count.fetch_add(1, Ordering::SeqCst);
                    empty_token_analytics_data(&period)
                },
            )
            .await
        };
        tokio::pin!(second);
        assert!(futures::poll!(second.as_mut()).is_pending());
        assert!(
            crate::test_support::wait::poll_within(
                async || futures::poll!(second.as_mut())
                    .is_ready()
                    .then_some(())
                    .ok_or_else(|| "request remains behind the blocked collector".into()),
                StdDuration::from_millis(50),
                "request must wait for the first collector",
            )
            .await
            .is_err(),
            "request finished before the first collector was released"
        );
        release.send(()).expect("release collect");

        let second = tokio::time::timeout(StdDuration::from_secs(5), second)
            .await
            .expect("second request finishes")
            .expect("second result");
        assert_eq!(collect_count.load(Ordering::SeqCst), 1);
        assert_eq!(second.cache_state, CacheState::Hit);
    }

    #[tokio::test]
    async fn panicking_token_analytics_collect_releases_the_period() {
        let suffix = TEST_PERIOD_SUFFIX.fetch_add(1, Ordering::SeqCst);
        let period = format!("test-panic-releases-{suffix}");
        let failed = collect_token_analytics_with_lock_using(
            &period,
            1,
            "Test Period",
            chrono::Utc::now(),
            false,
            |_start, _now, _label, _period| panic!("collect panicked"),
        )
        .await;
        assert!(failed.is_none());

        let next = tokio::time::timeout(
            StdDuration::from_secs(5),
            collect_token_analytics_with_lock_using(
                &period,
                1,
                "Test Period",
                chrono::Utc::now(),
                false,
                |_start, _now, _label, period| empty_token_analytics_data(&period),
            ),
        )
        .await
        .expect("the period lock must not stay held after a panic")
        .expect("next result");
        assert_eq!(next.cache_state, CacheState::Miss);
    }

    fn unique_receipt_start() -> chrono::DateTime<chrono::Utc> {
        let suffix = TEST_PERIOD_SUFFIX.fetch_add(1, Ordering::SeqCst) as i64;
        chrono::DateTime::from_timestamp(1_000_000 + suffix * 86_400, 0).expect("test start")
    }

    fn unique_receipt_period(name: &str) -> &'static str {
        let suffix = TEST_PERIOD_SUFFIX.fetch_add(1, Ordering::SeqCst);
        Box::leak(format!("test-{name}-{suffix}").into_boxed_str())
    }

    fn expired_instant() -> Instant {
        Instant::now()
            .checked_sub(CACHE_TTL + StdDuration::from_secs(1))
            .expect("expired instant")
    }

    fn counting_receipt_collect(
        count: &Arc<AtomicUsize>,
    ) -> impl FnOnce(
        chrono::DateTime<chrono::Utc>,
        chrono::DateTime<chrono::Utc>,
        &str,
    ) -> ReceiptData
    + Send
    + 'static {
        let count = Arc::clone(count);
        move |_start, _now, label| {
            count.fetch_add(1, Ordering::SeqCst);
            empty_receipt_data(label)
        }
    }

    #[tokio::test]
    async fn concurrent_receipt_requests_for_one_window_collect_once() {
        let period = unique_receipt_period("month");
        let start = unique_receipt_start();
        let now = chrono::Utc::now();
        let collect_count = Arc::new(AtomicUsize::new(0));

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let count = Arc::clone(&collect_count);
        let first = cached_or_collect_receipt_using(
            period,
            start,
            now,
            "This Month",
            move |_, _, label| {
                count.fetch_add(1, Ordering::SeqCst);
                started_tx.send(()).expect("collect started");
                crate::test_support::wait::recv_within(
                    &release_rx,
                    crate::test_support::wait::WAIT_CAP,
                );
                empty_receipt_data(label)
            },
        );
        tokio::pin!(first);
        assert!(futures::poll!(first.as_mut()).is_pending());
        crate::test_support::wait::await_within(started_rx, crate::test_support::wait::WAIT_CAP)
            .await
            .expect("collect started");
        let second = cached_or_collect_receipt_using(
            period,
            start,
            now,
            "This Month",
            counting_receipt_collect(&collect_count),
        );
        tokio::pin!(second);
        assert!(futures::poll!(second.as_mut()).is_pending());
        assert!(
            crate::test_support::wait::poll_within(
                async || futures::poll!(second.as_mut())
                    .is_ready()
                    .then_some(())
                    .ok_or_else(|| "request remains behind the blocked collector".into()),
                StdDuration::from_millis(50),
                "request must wait for the first collector",
            )
            .await
            .is_err(),
            "request finished before the first collector was released"
        );
        release_tx.send(()).expect("release first collect");
        let (first, second) = tokio::join!(first, second);

        assert_eq!(collect_count.load(Ordering::SeqCst), 1);
        let states = [first.expect("first").1, second.expect("second").1];
        assert!(states.contains(&CacheState::Miss) && states.contains(&CacheState::Hit));
    }

    #[tokio::test]
    async fn stale_receipt_is_served_while_one_background_collect_refreshes_it() {
        let period = unique_receipt_period("month");
        let start = unique_receipt_start();
        let window = receipt_window(start);
        RECEIPT_CACHE.lock().unwrap().insert(
            period,
            CachedReceipt {
                version: window,
                cached_at: expired_instant(),
                data: Arc::new(empty_receipt_data("stale")),
            },
        );
        let collect_count = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let count = Arc::clone(&collect_count);
        let now = chrono::Utc::now();

        let (data, state) =
            cached_or_collect_receipt_using(period, start, now, "fresh", move |_, _, label| {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = release_rx.recv();
                empty_receipt_data(label)
            })
            .await
            .expect("stale result");
        assert_eq!(
            (data.period_label.as_str(), state),
            ("stale", CacheState::Stale)
        );
        let (_, again) = cached_or_collect_receipt_using(
            period,
            start,
            now,
            "fresh",
            counting_receipt_collect(&collect_count),
        )
        .await
        .expect("second stale result");
        assert_eq!(again, CacheState::Stale);

        release_tx.send(()).expect("release refresh");
        let refreshed = crate::test_support::wait::poll_within(
            async || match read_cached_receipt(period, window) {
                Some((data, true)) => Ok(data),
                _ => Err("refreshed entry is not yet fresh".into()),
            },
            StdDuration::from_secs(5),
            "refreshed entry",
        )
        .await
        .expect("refreshed entry");
        assert_eq!(refreshed.period_label, "fresh");
        assert_eq!(collect_count.load(Ordering::SeqCst), 1);
    }

    fn combined_state(
        mut config: crate::config::Config,
        pool: Option<sqlx::PgPool>,
        peer: &str,
    ) -> AppState {
        config.cluster.enabled = true;
        config.cluster.nodes.entry(peer.into()).or_default();
        AppState {
            config: Arc::new(config),
            pg_pool: pool,
            broadcast_tx: crate::eventbus::new_broadcast(),
            batch_buffer: Default::default(),
            health_registry: None,
            cluster_instance_id: Some("here".into()),
        }
    }

    fn scanned(period: &str, total: f64, cache_state: CacheState) -> TokenAnalyticsCacheResult {
        let mut data = empty_token_analytics_data(period);
        data.receipt.total = total;
        TokenAnalyticsCacheResult {
            data: Arc::new(data),
            cache_state,
        }
    }

    #[tokio::test]
    async fn combined_statistics_do_not_pin_a_stale_local_scan() {
        let period = "stale-combined";
        let state = combined_state(Default::default(), None, "other");
        let headers = axum::http::HeaderMap::new();
        let stale = scanned(period, 1.0, CacheState::Stale);
        let first = statistics(&state, &headers, period, stale, false).await;
        assert_eq!(
            (first.data.receipt.total, first.cache_state),
            (1.0, CacheState::Stale)
        );
        let refreshed = scanned(period, 2.0, CacheState::Hit);
        let next = statistics(&state, &headers, period, refreshed, false).await;
        assert_eq!(next.data.receipt.total, 2.0);
    }

    #[cfg(unix)]
    async fn combined_with_peer(period: &'static str, age: chrono::Duration, fresh: bool) {
        use axum::{Json, Router, routing::get};
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let _loopback =
            crate::services::session_forwarding::loopback_seam::allow_loopback_for_test(address);
        let origin = format!("http://{address}");
        sqlx::query(
            "INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at)
             VALUES ('peer', 'online', $1, NOW())",
        )
        .bind(json!({"session_forwarding": true,
            "agentdesk_api": {"base_url": origin, "session_forwarding": true}}))
        .execute(&pool)
        .await
        .unwrap();
        let mut config = crate::config::Config::default();
        config.cluster.nodes.insert(
            "peer".into(),
            crate::config::ClusterNodeConfig {
                trusted_forward_origin: Some(origin),
                allow_private_forwarding: true,
                allow_insecure_http_forwarding: true,
            },
        );
        let state = combined_state(config, Some(pool.clone()), "peer");
        let peer_answer = |total: f64, age: chrono::Duration| {
            let mut data = empty_token_analytics_data(period);
            data.receipt.total = total;
            data.generated_at = (chrono::Utc::now() - age).to_rfc3339();
            data.computers = Some(crate::receipt::AnalyticsComputers {
                included: 1,
                total: 1,
                missing: vec![],
                timezones: vec!["+09:00".into()],
            });
            json!(data)
        };
        let answer = Arc::new(Mutex::new(peer_answer(10.0, age)));
        let served = Arc::clone(&answer);
        let peer = Router::new().route(
            "/api/token-analytics",
            get(move |uri: axum::http::Uri| async move {
                if uri.query().unwrap_or_default().contains("fresh=1") {
                    std::future::pending::<()>().await;
                }
                let body = served.lock().unwrap().clone();
                Json(body)
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
        let headers = axum::http::HeaderMap::new();
        let local = scanned(period, 1.0, CacheState::Hit);
        let first = statistics(&state, &headers, period, local, fresh).await;
        let computers = first.data.computers.as_ref().unwrap();
        assert_eq!((computers.included, computers.total), (2, 2));
        assert_eq!(
            (first.data.receipt.total, first.cache_state),
            (11.0, CacheState::Stale)
        );
        *answer.lock().unwrap() = peer_answer(20.0, chrono::Duration::zero());
        for expected in [CacheState::Miss, CacheState::Hit] {
            let local = scanned(period, 1.0, CacheState::Hit);
            let next = statistics(&state, &headers, period, local, false).await;
            assert_eq!(
                (next.data.receipt.total, next.cache_state),
                (21.0, expected)
            );
        }
        server.abort();
        pool.close().await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn combined_statistics_do_not_pin_an_old_scan_from_another_computer_pg() {
        combined_with_peer("stale-peer", chrono::Duration::hours(10), false).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refreshing_statistics_keeps_a_computer_that_is_slow_to_rescan_pg() {
        combined_with_peer("slow-peer", chrono::Duration::zero(), true).await;
    }
}
