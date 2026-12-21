use axum::{
    Json,
    extract::State,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{Datelike, Local, TimeZone};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{
    Arc, LazyLock, Mutex, OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration as StdDuration, Instant};

mod single_flight;

use super::AppState;
use crate::error::{AppError, AppResult};
use crate::receipt;
pub(super) use single_flight::KeyedLocks;

#[derive(Debug, Deserialize)]
pub struct ReceiptQuery {
    /// Period: "today", "week", "month", "ratelimit", or "all"
    period: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TokenAnalyticsQuery {
    /// Period: "7d", "30d", or "90d"
    period: Option<String>,
    /// When true, bypass the in-process cache and re-scan disk. Set by the
    /// dashboard's explicit Refresh button so manual refreshes always see
    /// the freshest possible numbers. Accepts `fresh=1` as emitted by the
    /// dashboard Refresh button, plus common boolean spellings.
    fresh: Option<String>,
}

/// A token-analytics scan of `~/.claude/projects` + `~/.codex/sessions` takes
/// 17-84 s, so entries are kept per period (7d / 30d / 90d) and served stale
/// past this TTL while one background scan refreshes them.
const TOKEN_ANALYTICS_CACHE_TTL: StdDuration = StdDuration::from_secs(10 * 60);

struct CachedAnalytics {
    cached_at: Instant,
    refresh_generation: u64,
    data: Arc<receipt::TokenAnalyticsData>,
}

static TOKEN_ANALYTICS_CACHE: OnceLock<Mutex<HashMap<String, CachedAnalytics>>> = OnceLock::new();
static TOKEN_ANALYTICS_REFRESH_GENERATION: AtomicU64 = AtomicU64::new(0);

fn token_analytics_cache() -> &'static Mutex<HashMap<String, CachedAnalytics>> {
    TOKEN_ANALYTICS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

static TOKEN_ANALYTICS_COLLECT_LOCKS: LazyLock<KeyedLocks> = LazyLock::new(KeyedLocks::default);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheState {
    Hit,
    /// Served past the TTL while a background collect refreshes the entry.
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
    pub(crate) data: Arc<receipt::TokenAnalyticsData>,
    pub(crate) cache_state: CacheState,
}

/// The cached entry and whether it is still within the TTL.
fn read_cached_token_analytics(period: &str) -> Option<(Arc<receipt::TokenAnalyticsData>, bool)> {
    let cache = token_analytics_cache().lock().ok()?;
    let entry = cache.get(period)?;
    Some((
        Arc::clone(&entry.data),
        entry.cached_at.elapsed() <= TOKEN_ANALYTICS_CACHE_TTL,
    ))
}

fn cached_token_analytics_refresh_generation(period: &str) -> u64 {
    token_analytics_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(period).map(|entry| entry.refresh_generation))
        .unwrap_or(0)
}

fn read_cached_token_analytics_refreshed_after(
    period: &str,
    refresh_generation: u64,
) -> Option<Arc<receipt::TokenAnalyticsData>> {
    let cache = token_analytics_cache().lock().ok()?;
    let entry = cache.get(period)?;
    if entry.refresh_generation <= refresh_generation
        || entry.cached_at.elapsed() > TOKEN_ANALYTICS_CACHE_TTL
    {
        return None;
    }
    Some(Arc::clone(&entry.data))
}

fn write_cached_token_analytics(
    period: &str,
    data: Arc<receipt::TokenAnalyticsData>,
    refreshed: bool,
) {
    if let Ok(mut cache) = token_analytics_cache().lock() {
        let refresh_generation = if refreshed {
            TOKEN_ANALYTICS_REFRESH_GENERATION.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            0
        };
        cache.insert(
            period.to_string(),
            CachedAnalytics {
                cached_at: Instant::now(),
                refresh_generation,
                data,
            },
        );
    }
}

/// Cache-or-collect shared by `/api/token-analytics` and `/api/home/kpi-trends`.
/// Only a period with no entry at all waits for a scan; a stale entry is
/// returned at once and refreshed by one detached, single-flight collect.
/// Misses and `fresh=1` refreshes run detached under the period lock too, so an
/// aborted request still fills the cache. `None` means the scan task panicked.
pub(crate) async fn cached_or_collect_token_analytics(
    period_id: &str,
    days: i64,
    label: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<TokenAnalyticsCacheResult> {
    cached_or_collect_token_analytics_using(period_id, days, label, now, scan_token_analytics).await
}

fn scan_token_analytics(
    start: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
    label: String,
    period: String,
) -> receipt::TokenAnalyticsData {
    receipt::collect_token_analytics(start, now, &label, &period)
}

async fn cached_or_collect_token_analytics_using<Collect>(
    period_id: &str,
    days: i64,
    label: &str,
    now: chrono::DateTime<chrono::Utc>,
    collect: Collect,
) -> Option<TokenAnalyticsCacheResult>
where
    Collect: FnOnce(
            chrono::DateTime<chrono::Utc>,
            chrono::DateTime<chrono::Utc>,
            String,
            String,
        ) -> receipt::TokenAnalyticsData
        + Send
        + 'static,
{
    match read_cached_token_analytics(period_id) {
        Some((data, true)) => Some(TokenAnalyticsCacheResult {
            data,
            cache_state: CacheState::Hit,
        }),
        Some((data, false)) => {
            let refresh = collect_token_analytics_under_lock(
                period_id.to_string(),
                days,
                label.to_string(),
                now,
                false,
                0,
                collect,
            );
            TOKEN_ANALYTICS_COLLECT_LOCKS.spawn_if_idle(period_id, async move {
                refresh.await;
            });
            Some(TokenAnalyticsCacheResult {
                data,
                cache_state: CacheState::Stale,
            })
        }
        None => {
            collect_token_analytics_with_lock_using(period_id, days, label, now, false, collect)
                .await
        }
    }
}

async fn collect_token_analytics_with_lock(
    period_id: &str,
    days: i64,
    label: &str,
    now: chrono::DateTime<chrono::Utc>,
    bypass_cache: bool,
) -> Option<TokenAnalyticsCacheResult> {
    collect_token_analytics_with_lock_using(
        period_id,
        days,
        label,
        now,
        bypass_cache,
        scan_token_analytics,
    )
    .await
}

async fn collect_token_analytics_with_lock_using<Collect>(
    period_id: &str,
    days: i64,
    label: &str,
    now: chrono::DateTime<chrono::Utc>,
    bypass_cache: bool,
    collect: Collect,
) -> Option<TokenAnalyticsCacheResult>
where
    Collect: FnOnce(
            chrono::DateTime<chrono::Utc>,
            chrono::DateTime<chrono::Utc>,
            String,
            String,
        ) -> receipt::TokenAnalyticsData
        + Send
        + 'static,
{
    let refresh_generation_before_wait = if bypass_cache {
        cached_token_analytics_refresh_generation(period_id)
    } else {
        0
    };
    let work = collect_token_analytics_under_lock(
        period_id.to_string(),
        days,
        label.to_string(),
        now,
        bypass_cache,
        refresh_generation_before_wait,
        collect,
    );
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

fn token_analytics_period_start(
    now: chrono::DateTime<chrono::Utc>,
    days: i64,
) -> chrono::DateTime<chrono::Utc> {
    let local_now = now.with_timezone(&Local);
    let start_date = local_now.date_naive() - chrono::Duration::days(days.saturating_sub(1));
    Local
        .from_local_datetime(&start_date.and_hms_opt(0, 0, 0).unwrap())
        .single()
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_else(|| now - chrono::Duration::days(days))
}

async fn collect_token_analytics_under_lock<Collect>(
    period_id: String,
    days: i64,
    label: String,
    now: chrono::DateTime<chrono::Utc>,
    bypass_cache: bool,
    refresh_generation_before_wait: u64,
    collect: Collect,
) -> Option<TokenAnalyticsCacheResult>
where
    Collect: FnOnce(
            chrono::DateTime<chrono::Utc>,
            chrono::DateTime<chrono::Utc>,
            String,
            String,
        ) -> receipt::TokenAnalyticsData
        + Send
        + 'static,
{
    let cached = if bypass_cache {
        read_cached_token_analytics_refreshed_after(&period_id, refresh_generation_before_wait)
    } else {
        read_cached_token_analytics(&period_id)
            .filter(|(_, fresh)| *fresh)
            .map(|(data, _)| data)
    };
    if let Some(cached) = cached {
        return Some(TokenAnalyticsCacheResult {
            data: cached,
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

/// Spawn a detached post-boot prewarm for the token-analytics in-process cache.
/// This is intentionally best-effort: the server starts accepting requests
/// without waiting for filesystem scans, and the single-flight cache path below
/// still protects first requests if they beat the prewarm.
pub(crate) fn spawn_token_analytics_cache_prewarm() {
    tokio::spawn(async {
        tokio::time::sleep(StdDuration::from_secs(2)).await;
        prewarm_token_analytics_cache().await;
    });
}

/// Pre-warm the token-analytics in-process cache for every period the
/// dashboard requests on first paint. The first home/stats visit on a fresh
/// dcserver previously paid the ~9s filesystem scan synchronously while the
/// user watched a placeholder; the detached boot hook now calls this shortly
/// after boot, and concurrent first requests share the same single-flight
/// collector if they arrive before the prewarm completes.
///
/// We deliberately stagger periods so the three blocking scans don't pile up
/// onto the same blocking pool slot at the same moment, and we tolerate
/// individual failures so a transient parse error in one period doesn't
/// kill the prewarm for the others.
pub async fn prewarm_token_analytics_cache() {
    const PREWARM_PERIODS: [(&str, i64, &str); 3] = [
        ("7d", 7, "Last 7 Days"),
        ("30d", 30, "Last 30 Days"),
        ("90d", 90, "Last 90 Days"),
    ];
    prewarm_token_analytics_cache_with(&PREWARM_PERIODS, chrono::Utc::now(), |specs, end| {
        receipt::collect_token_analytics_batch(specs, end)
    })
    .await;
}

async fn prewarm_token_analytics_cache_with<Collect>(
    periods: &[(&str, i64, &str)],
    now: chrono::DateTime<chrono::Utc>,
    collect: Collect,
) where
    Collect: FnOnce(
            &[receipt::TokenAnalyticsPeriodSpec<'_>],
            chrono::DateTime<chrono::Utc>,
        ) -> Vec<receipt::TokenAnalyticsData>
        + Send
        + 'static,
{
    let locks: Vec<_> = periods
        .iter()
        .map(|(period, _, _)| TOKEN_ANALYTICS_COLLECT_LOCKS.lock_for(period))
        .collect();
    let mut guards = Vec::with_capacity(locks.len());
    for lock in &locks {
        guards.push(lock.lock().await);
    }

    let missing: Vec<(String, String, chrono::DateTime<chrono::Utc>)> = periods
        .iter()
        .filter(|(period, _, _)| !matches!(read_cached_token_analytics(period), Some((_, true))))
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
        let specs: Vec<receipt::TokenAnalyticsPeriodSpec<'_>> = missing
            .iter()
            .map(|(period, label, start)| receipt::TokenAnalyticsPeriodSpec {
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

/// `/api/receipt` keeps one entry per period, valid only for the window start it
/// was collected for (a new day or rate-limit window misses); past this TTL the
/// entry is served stale while one background collect refreshes it.
const RECEIPT_CACHE_TTL: StdDuration = StdDuration::from_secs(10 * 60);

struct CachedReceipt {
    window: i64,
    cached_at: Instant,
    data: Arc<receipt::ReceiptData>,
}

static RECEIPT_CACHE: LazyLock<Mutex<HashMap<&'static str, CachedReceipt>>> =
    LazyLock::new(Default::default);
static RECEIPT_COLLECT_LOCKS: LazyLock<KeyedLocks> = LazyLock::new(KeyedLocks::default);

/// Minute precision keeps the rolling fallback windows (`now - N days`) shareable.
fn receipt_window(start: chrono::DateTime<chrono::Utc>) -> i64 {
    start.timestamp().div_euclid(60)
}

/// The period's entry if it covers `window`, and whether it is within the TTL.
fn read_cached_receipt(period_id: &str, window: i64) -> Option<(Arc<receipt::ReceiptData>, bool)> {
    let cache = RECEIPT_CACHE.lock().ok()?;
    let entry = cache
        .get(period_id)
        .filter(|entry| entry.window == window)?;
    Some((
        Arc::clone(&entry.data),
        entry.cached_at.elapsed() <= RECEIPT_CACHE_TTL,
    ))
}

fn write_cached_receipt(period_id: &'static str, window: i64, data: Arc<receipt::ReceiptData>) {
    if let Ok(mut cache) = RECEIPT_CACHE.lock() {
        cache.insert(
            period_id,
            CachedReceipt {
                window,
                cached_at: Instant::now(),
                data,
            },
        );
    }
}

/// Cache-or-collect for one receipt window. Misses and stale refreshes run
/// single-flight in a detached task, so an aborted request still fills it.
async fn cached_or_collect_receipt_using<Collect>(
    period_id: &'static str,
    start: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
    label: &'static str,
    collect: Collect,
) -> Result<(Arc<receipt::ReceiptData>, CacheState), String>
where
    Collect: FnOnce(
            chrono::DateTime<chrono::Utc>,
            chrono::DateTime<chrono::Utc>,
            &str,
        ) -> receipt::ReceiptData
        + Send
        + 'static,
{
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

/// GET /api/receipt?period=month
pub async fn get_receipt(
    State(state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<ReceiptQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let period = params.period.as_deref().unwrap_or("month");
    let now = chrono::Utc::now();
    let local_now = now.with_timezone(&Local);

    let (period_id, start, label) = match period {
        "today" => {
            // Local midnight (not UTC) so "Today" matches the user's calendar day.
            let local_midnight = Local
                .with_ymd_and_hms(
                    local_now.year(),
                    local_now.month(),
                    local_now.day(),
                    0,
                    0,
                    0,
                )
                .single()
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .unwrap_or_else(|| now - chrono::Duration::hours(24));
            ("today", local_midnight, "Today")
        }
        "week" => {
            // Calendar week: Monday 00:00 local time.
            let days_since_mon = local_now.weekday().num_days_from_monday();
            let monday = local_now.date_naive() - chrono::Duration::days(days_since_mon as i64);
            let local_monday = Local
                .from_local_datetime(&monday.and_hms_opt(0, 0, 0).unwrap())
                .single()
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .unwrap_or_else(|| now - chrono::Duration::days(7));
            ("week", local_monday, "This Week")
        }
        "month" => {
            // Calendar month: 1st day 00:00 local time.
            let first = Local
                .with_ymd_and_hms(local_now.year(), local_now.month(), 1, 0, 0, 0)
                .single()
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .unwrap_or_else(|| now - chrono::Duration::days(30));
            ("month", first, "This Month")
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

    Ok((StatusCode::OK, Json(json!(data.as_ref()))))
}

/// GET /api/token-analytics?period=30d&fresh=1
pub async fn get_token_analytics(
    State(_state): State<AppState>,
    axum::extract::Query(params): axum::extract::Query<TokenAnalyticsQuery>,
) -> Response {
    let started = Instant::now();
    let period = params.period.as_deref().unwrap_or("30d");
    let bypass_cache = parse_token_analytics_fresh_param(params.fresh.as_deref());
    let now = chrono::Utc::now();

    let (days, label, period_id) = match period {
        "7d" => (7_i64, "Last 7 Days", "7d"),
        "90d" => (90_i64, "Last 90 Days", "90d"),
        _ => (30_i64, "Last 30 Days", "30d"),
    };

    let result = match if bypass_cache {
        collect_token_analytics_with_lock(period_id, days, label, now, true).await
    } else {
        cached_or_collect_token_analytics(period_id, days, label, now).await
    } {
        Some(result) => result,
        None => {
            let elapsed_ms = started.elapsed().as_millis();
            tracing::warn!(period = period_id, elapsed_ms, "token-analytics failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "collection failed"})),
            )
                .into_response();
        }
    };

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

fn build_token_analytics_response(
    data: &receipt::TokenAnalyticsData,
    period_id: &str,
    elapsed_ms: u128,
    cache_state: &'static str,
) -> Response {
    let mut response = (StatusCode::OK, Json(json!(data))).into_response();
    let headers = response.headers_mut();
    // Browser-side SWR window: served instantly within 15 s, falls back to
    // stale-while-revalidate for 5 min so cross-page navigation paints
    // immediately while the in-process cache below absorbs the actual
    // origin work. The frontend explicit Refresh button passes `?fresh=1`
    // (and `cache: "reload"`) so the response also bypasses both layers.
    headers.insert(
        "Cache-Control",
        HeaderValue::from_static("private, max-age=15, stale-while-revalidate=300"),
    );
    if let Ok(value) = HeaderValue::from_str(period_id) {
        // Vary on the period query parameter so the 7d / 30d / 90d entries
        // never collide in the cache.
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

    #[test]
    fn token_analytics_response_sets_cache_and_period_headers() {
        let data = empty_token_analytics_data("30d");
        let response =
            build_token_analytics_response(&data, "30d", 123, CacheState::Hit.as_header_value());

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get("X-Token-Analytics-Period")
                .and_then(|value| value.to_str().ok()),
            Some("30d")
        );
        assert_eq!(
            response
                .headers()
                .get("X-Response-Time-Ms")
                .and_then(|value| value.to_str().ok()),
            Some("123")
        );
        assert_eq!(
            response
                .headers()
                .get("X-Token-Analytics-Cache")
                .and_then(|value| value.to_str().ok()),
            Some("hit")
        );
    }

    /// Starts a token-analytics miss whose collect blocks until `release` is
    /// sent, and returns once the collect is running.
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

    /// A receipt window no other test uses, so parallel tests never share a key.
    fn unique_receipt_start() -> chrono::DateTime<chrono::Utc> {
        let suffix = TEST_PERIOD_SUFFIX.fetch_add(1, Ordering::SeqCst) as i64;
        chrono::DateTime::from_timestamp(1_000_000 + suffix * 86_400, 0).expect("test start")
    }

    /// A receipt period no other test uses, so parallel tests never share an entry.
    fn unique_receipt_period(name: &str) -> &'static str {
        let suffix = TEST_PERIOD_SUFFIX.fetch_add(1, Ordering::SeqCst);
        Box::leak(format!("test-{name}-{suffix}").into_boxed_str())
    }

    fn expired_instant() -> Instant {
        Instant::now()
            .checked_sub(
                TOKEN_ANALYTICS_CACHE_TTL.max(RECEIPT_CACHE_TTL) + StdDuration::from_secs(1),
            )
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
                window,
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

    #[tokio::test]
    async fn prewarm_populates_all_periods_in_single_scan_and_reuses_file_cache() {
        let home = tempfile::tempdir().expect("tempdir");
        let claude_dir = home.path().join(".claude/projects/-tmp-workspaces-alpha");
        let codex_dir = home.path().join(".codex/sessions/2026/10");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::create_dir_all(&codex_dir).unwrap();

        let claude_file = claude_dir.join("session.jsonl");
        let codex_file = codex_dir.join("rollout.jsonl");
        let now: chrono::DateTime<chrono::Utc> = "2026-10-14T12:00:00Z".parse().unwrap();

        let claude_line_1 = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-10-12T10:00:00Z",
            "sessionId": "claude-prewarm-1",
            "requestId": "req-1",
            "message": {
                "model": "claude-sonnet-4-5",
                "usage": {"input_tokens": 100, "output_tokens": 50}
            }
        })
        .to_string();
        std::fs::write(&claude_file, format!("{claude_line_1}\n")).unwrap();

        let codex_lines = [
            r#"{"type":"session_meta","payload":{"id":"codex-prewarm-1"}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-5.4"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-12T11:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":60,"cached_input_tokens":20,"output_tokens":30}}}}"#,
        ]
        .join("\n")
            + "\n";
        std::fs::write(&codex_file, codex_lines).unwrap();

        let suffix = TEST_PERIOD_SUFFIX.fetch_add(1, Ordering::SeqCst);
        let p7 = format!("test-prewarm-7d-{suffix}");
        let p30 = format!("test-prewarm-30d-{suffix}");
        let p90 = format!("test-prewarm-90d-{suffix}");
        let periods = [
            (p7.as_str(), 7_i64, "Last 7 Days"),
            (p30.as_str(), 30_i64, "Last 30 Days"),
            (p90.as_str(), 90_i64, "Last 90 Days"),
        ];

        let batch_scans = Arc::new(AtomicUsize::new(0));
        let batch_scans_for_cb = Arc::clone(&batch_scans);
        let home_path = home.path().to_path_buf();
        prewarm_token_analytics_cache_with(&periods, now, move |specs, end| {
            batch_scans_for_cb.fetch_add(1, Ordering::SeqCst);
            receipt::collect_token_analytics_batch_from_home(&home_path, specs, end)
        })
        .await;

        assert_eq!(batch_scans.load(Ordering::SeqCst), 1);
        assert_eq!(receipt::file_parse_count_under(home.path()), 2);

        for (period, days, label) in &periods {
            let hit = cached_or_collect_token_analytics_using(
                period,
                *days,
                label,
                now,
                |_start, _now, _label, _period| {
                    panic!("prewarmed period must be served from TOKEN_ANALYTICS_CACHE");
                },
            )
            .await
            .expect("cached period");
            assert_eq!(hit.cache_state, CacheState::Hit);
            assert_eq!(hit.data.summary.total_tokens, 240);
        }

        let home_for_fresh = home.path().to_path_buf();
        let fresh_unchanged = collect_token_analytics_with_lock_using(
            &p30,
            30,
            "Last 30 Days",
            now,
            true,
            move |start, end, label, period| {
                receipt::collect_token_analytics_from_home(
                    &home_for_fresh,
                    start,
                    end,
                    &label,
                    &period,
                )
            },
        )
        .await
        .expect("fresh result");
        assert_eq!(fresh_unchanged.cache_state, CacheState::Bypass);
        assert_eq!(receipt::file_parse_count_under(home.path()), 2);
        assert_eq!(fresh_unchanged.data.summary.total_tokens, 240);

        let claude_line_2 = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-10-13T10:00:00Z",
            "sessionId": "claude-prewarm-1",
            "requestId": "req-2",
            "message": {
                "model": "claude-sonnet-4-5",
                "usage": {"input_tokens": 40, "output_tokens": 10}
            }
        })
        .to_string();
        std::fs::write(&claude_file, format!("{claude_line_1}\n{claude_line_2}\n")).unwrap();

        let home_for_modified = home.path().to_path_buf();
        let fresh_modified = collect_token_analytics_with_lock_using(
            &p30,
            30,
            "Last 30 Days",
            now,
            true,
            move |start, end, label, period| {
                receipt::collect_token_analytics_from_home(
                    &home_for_modified,
                    start,
                    end,
                    &label,
                    &period,
                )
            },
        )
        .await
        .expect("fresh modified result");
        assert_eq!(fresh_modified.cache_state, CacheState::Bypass);
        assert_eq!(receipt::file_parse_count_under(home.path()), 3);
        assert_eq!(receipt::file_parse_count_for(&claude_file), 2);
        assert_eq!(receipt::file_parse_count_for(&codex_file), 1);
        assert_eq!(fresh_modified.data.summary.total_tokens, 290);

        let receipt_period = unique_receipt_period("shared-cache");
        let receipt_start = token_analytics_period_start(now, 30);
        let home_for_receipt = home.path().to_path_buf();
        let (receipt_data, receipt_state) = cached_or_collect_receipt_using(
            receipt_period,
            receipt_start,
            now,
            "Last 30 Days",
            move |start, end, label| {
                receipt::collect_from_home(&home_for_receipt, start, end, label)
            },
        )
        .await
        .expect("receipt result");
        assert_eq!(receipt_state, CacheState::Miss);
        assert_eq!(receipt::file_parse_count_under(home.path()), 3);
        let receipt_tokens: u64 = receipt_data.models.iter().map(|m| m.total_tokens).sum();
        assert_eq!(receipt_tokens, 290);
        assert_eq!(receipt_data.stats.total_sessions, 2);
        assert_eq!(receipt_data.stats.total_messages, 3);
    }
}
