//! Periodic provider rate-limit sync (`rate_limit_sync_loop`) and the Claude leg's fetch/backoff
//! wiring. Slice A of #5727 moved these bodies here verbatim; this slice adds the 429 backoff
//! ([`self::backoff`]) and the pressure floor that keeps the base cadence while the
//! dispatch gate still defers on Claude's cached telemetry.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use sqlx::PgPool;

use crate::domain::provider::ProviderKind;
use crate::services::platform::apply_binary_resolution;
use crate::services::provider_usage::{policy, snapshots};

pub(crate) mod backoff;
#[cfg(test)]
mod tracker_snapshot;

use super::{
    CLAUDE_RATE_LIMIT_FORCED_REFRESH_TIMEOUT, claude_rate_limit_refresh_lock,
    measured_quota_percent, refresh_dispatch_gate_snapshots, upsert_rate_limit_cache_entry,
};

type Buckets = Vec<serde_json::Value>;
const ANTIGRAVITY_USAGE_TIMEOUT: Duration = Duration::from_secs(15);

/// Classifies one Claude sync result for the backoff schedule.
fn classify_claude_sync_result(
    result: &Result<usize, anyhow::Error>,
) -> backoff::ClaudeSyncOutcome {
    use backoff::{ClaudeSyncOutcome, ClaudeUsageRateLimited};
    match result {
        Ok(_) => ClaudeSyncOutcome::Success,
        Err(error) => match error.downcast_ref::<ClaudeUsageRateLimited>() {
            Some(rate_limited) => ClaudeSyncOutcome::RateLimited {
                retry_after: rate_limited.retry_after,
            },
            None => ClaudeSyncOutcome::OtherError,
        },
    }
}

/// One tick's resolver → pressure → hold decision, shared by the loop and its regression test.
async fn claude_tick_should_attempt(
    backoff: &mut backoff::ClaudeSyncBackoff,
    now: std::time::Instant,
    pg_pool: &PgPool,
    now_unix: i64,
) -> (bool, Option<u64>) {
    let danger = policy::effective_danger_pct_pg(pg_pool).await;
    if snapshots::is_deferring("claude", danger, now_unix) {
        backoff.release_hold();
    }
    (backoff.should_attempt(now), danger)
}

pub(super) async fn rate_limit_sync_loop(pg_pool: Arc<PgPool>) {
    // Keep display-only collection off the dispatch snapshot refresh cadence.
    tokio::join!(
        sync_dispatch_rate_limits_loop(&pg_pool),
        sync_antigravity_rate_limits_loop(&pg_pool),
    );
}

async fn sync_dispatch_rate_limits_loop(pg_pool: &PgPool) {
    use backoff::{
        ClaudeSyncBackoff, ClaudeSyncOutcome, RATE_LIMIT_SYNC_BASE_INTERVAL,
        RATE_LIMIT_SYNC_MAX_BACKOFF,
    };
    use std::time::Instant;

    let interval = RATE_LIMIT_SYNC_BASE_INTERVAL;
    // Immediately on startup, then every 2 minutes; only the Claude leg backs
    // off after 429s.
    let mut first = true;
    let mut claude_backoff = ClaudeSyncBackoff::new(interval, RATE_LIMIT_SYNC_MAX_BACKOFF);

    loop {
        if !first {
            tokio::time::sleep(interval).await;
        }
        first = false;

        let now = Instant::now();
        // #5727: while the gate still defers on Claude's cached telemetry, keep the base cadence
        // — nothing bounds one iteration, so no longer hold is *provably* short enough to
        // re-observe that pressure before the stale window expires, and base is the pre-PR floor.
        let now_unix = chrono::Utc::now().timestamp();
        if claude_tick_should_attempt(&mut claude_backoff, now, pg_pool, now_unix)
            .await
            .0
        {
            let claude_result = sync_claude_rate_limit_cache_once_serialized(pg_pool).await;
            let outcome = classify_claude_sync_result(&claude_result);
            let is_rate_limited = matches!(outcome, ClaudeSyncOutcome::RateLimited { .. });
            let at = Instant::now();
            let delay = claude_backoff.record(outcome, at);
            if is_rate_limited {
                // First 429 of a streak is WARN, the rest INFO.
                let consecutive_429 = claude_backoff.consecutive_rate_limits();
                let backoff_secs = delay.as_secs();
                if consecutive_429 <= 1 {
                    tracing::warn!(
                        backoff_secs,
                        "[rate-limit-sync] Claude rate_limit fetch rate limited (429); backing off"
                    );
                } else {
                    tracing::info!(
                        backoff_secs,
                        consecutive_429,
                        "[rate-limit-sync] Claude still rate limited (429); backing off"
                    );
                }
            }
        } else {
            tracing::debug!(
                remaining_secs = claude_backoff.remaining(now).as_secs(),
                "[rate-limit-sync] Claude fetch skipped: 429 backoff in effect"
            );
        }

        // --- Codex: ~/.codex/auth.json (CLI subscription), else OPENAI_API_KEY ---
        let codex_result = if let Some(token) = crate::services::provider_auth::codex_access_token()
        {
            fetch_codex_oauth_usage(&token).await
        } else if let Ok(api_key) = std::env::var("OPENAI_API_KEY") {
            fetch_openai_rate_limits(&api_key).await
        } else {
            Err(anyhow::anyhow!("no Codex credentials found"))
        };
        match codex_result {
            Ok(buckets) => {
                let data = serde_json::json!({ "buckets": buckets }).to_string();
                let now = chrono::Utc::now().timestamp();
                upsert_rate_limit_cache_entry(pg_pool, "codex", "default", &data, now).await;
                tracing::info!("[rate-limit-sync] Codex: {} buckets cached", buckets.len());
            }
            Err(e) => {
                tracing::warn!("[rate-limit-sync] Codex rate_limit fetch failed: {e}");
            }
        }

        super::sync_named_profile_rate_limits(pg_pool).await;

        // feature: rate-limit-aware-dispatch-gate — refresh the pressure +
        // agent→provider snapshots the gate reads O(1) off the dispatch path.
        refresh_dispatch_gate_snapshots_serialized(pg_pool).await;
    }
}

async fn sync_antigravity_rate_limits_loop(pg_pool: &PgPool) {
    let mut interval = tokio::time::interval(backoff::RATE_LIMIT_SYNC_BASE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut warned_of_failure = false;
    loop {
        interval.tick().await;
        let Some(result) = antigravity_usage_tick(|| async {
            let command = tokio::task::spawn_blocking(antigravity_usage_command).await??;
            fetch_antigravity_usage(command, ANTIGRAVITY_USAGE_TIMEOUT).await
        })
        .await
        else {
            continue;
        };
        match cache_antigravity_usage(pg_pool, result).await {
            Ok(()) => warned_of_failure = false,
            Err(error) if !warned_of_failure => {
                tracing::warn!("[rate-limit-sync] Antigravity rate_limit fetch failed: {error:#}");
                warned_of_failure = true;
            }
            Err(_) => {}
        }
    }
}

/// One collection pass; hosts without an Antigravity agent never spawn `agy` (it writes into HOME).
async fn antigravity_usage_tick<F: std::future::Future<Output = anyhow::Result<Buckets>>>(
    fetch: impl FnOnce() -> F,
) -> Option<anyhow::Result<Buckets>> {
    if !antigravity_usage_enabled() {
        return None;
    }
    Some(fetch().await)
}

/// Both agent sources count: agentdesk.yaml `agents` and org.yaml agents/channel bindings.
fn antigravity_usage_enabled() -> bool {
    crate::config::runtime_config_optional().is_some_and(|c| config_uses_antigravity(&c))
        || crate::services::discord::org_schema::org_binds_provider(&ProviderKind::Antigravity)
}

/// True when an agent's default provider or a channel binding resolves to Antigravity.
fn config_uses_antigravity(config: &crate::config::Config) -> bool {
    let is_agy = |raw: &str| ProviderKind::from_str(raw) == Some(ProviderKind::Antigravity);
    config.agents.iter().any(|agent| {
        is_agy(&agent.provider)
            || agent
                .channels
                .iter()
                .any(|(key, channel)| match channel.provider() {
                    Some(provider) => is_agy(&provider),
                    None => is_agy(key) && channel.target().is_some(),
                })
    })
}

fn antigravity_usage_command() -> anyhow::Result<std::process::Command> {
    let resolution = crate::services::platform::resolve_agy_binary();
    let path = resolution
        .resolved_path
        .as_deref()
        .context("agy not found")?;
    let mut command = std::process::Command::new(path);
    apply_binary_resolution(&mut command, &resolution);
    crate::config::test_instance::environment::configure_child_command(&mut command)
        .map_err(anyhow::Error::msg)?;
    Ok(command)
}

async fn fetch_antigravity_usage(
    command: std::process::Command,
    timeout: Duration,
) -> anyhow::Result<Buckets> {
    let mut command = tokio::process::Command::from(command);
    command
        .args(["usage", "--json"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .context("agy usage timed out")?
        .context("could not execute agy usage")?;
    if !output.status.success() {
        bail!("agy usage exited with {}", output.status);
    }
    parse_antigravity_usage(&output.stdout)
}

fn parse_antigravity_usage(stdout: &[u8]) -> anyhow::Result<Buckets> {
    let data: serde_json::Value =
        serde_json::from_slice(stdout).context("invalid agy usage JSON")?;
    let groups = data["command"]["data"]["groups"]
        .as_array()
        .context("agy usage groups missing")?;
    let mut buckets = Vec::new();
    for group in groups {
        for bucket in group["buckets"]
            .as_array()
            .context("agy usage buckets missing")?
        {
            let name = match bucket["id"]
                .as_str()
                .context("agy usage bucket id missing")?
            {
                "gemini-weekly" => "7d Gemini",
                "gemini-5h" => "5h Gemini",
                "3p-weekly" => "7d Claude·GPT",
                "3p-5h" => "5h Claude·GPT",
                _ => continue,
            };
            let fraction = bucket["remaining_fraction"]
                .as_f64()
                .filter(|fraction| (0.0..=1.0).contains(fraction));
            let reset = match &bucket["reset_time"] {
                serde_json::Value::String(text) if !text.is_empty() => Some(
                    chrono::DateTime::parse_from_rfc3339(text)
                        .ok()
                        .context("invalid agy usage reset time")?
                        .timestamp(),
                ),
                serde_json::Value::Null | serde_json::Value::String(_) => None,
                _ => bail!("agy usage reset missing"),
            };
            let used = fraction.map(|value| ((1.0 - value) * 100.0).round() as i64);
            buckets.push(serde_json::json!({
                "name": name,
                "limit": 100,
                "used": used,
                "remaining": used.map(|value| 100 - value),
                "reset": reset,
            }));
        }
    }
    if buckets.is_empty() {
        bail!("agy usage returned no recognized buckets");
    }
    Ok(buckets)
}

async fn cache_antigravity_usage(
    pg_pool: &PgPool,
    result: anyhow::Result<Buckets>,
) -> anyhow::Result<()> {
    let fetched = chrono::Utc::now();
    crate::services::turn_summary_line::quota::antigravity::publish(
        Some(crate::services::provider_auth_profile::DEFAULT_PROFILE_ID),
        result.as_deref().ok(),
        fetched,
    );
    let buckets = result?;
    let data = serde_json::json!({ "buckets": buckets }).to_string();
    upsert_rate_limit_cache_entry(
        pg_pool,
        ProviderKind::Antigravity.as_str(),
        "default",
        &data,
        fetched.timestamp(),
    )
    .await;
    Ok(())
}

async fn sync_claude_rate_limit_cache_once_serialized(
    pg_pool: &PgPool,
) -> Result<usize, anyhow::Error> {
    let _guard = claude_rate_limit_refresh_lock().lock().await;
    sync_claude_rate_limit_cache_once(pg_pool).await
}

pub(super) async fn sync_claude_rate_limit_cache_once_and_refresh_dispatch_gate_serialized(
    pg_pool: &PgPool,
) -> Result<usize, anyhow::Error> {
    let _guard = claude_rate_limit_refresh_lock().lock().await;
    let bucket_count = sync_claude_rate_limit_cache_once(pg_pool).await?;
    refresh_dispatch_gate_snapshots(pg_pool).await;
    Ok(bucket_count)
}

async fn refresh_dispatch_gate_snapshots_serialized(pg_pool: &PgPool) {
    let _guard = claude_rate_limit_refresh_lock().lock().await;
    refresh_dispatch_gate_snapshots(pg_pool).await;
}

async fn sync_claude_rate_limit_cache_once(pg_pool: &PgPool) -> Result<usize, anyhow::Error> {
    // Priority: 1) OAuth token (Claude Code subscription), 2) ANTHROPIC_API_KEY.
    let claude_result =
        if let Some(token) = crate::services::provider_auth::claude_oauth_token_blocking().await {
            fetch_claude_oauth_usage(&token).await
        } else if let Ok(api_key) = std::env::var("ANTHROPIC_API_KEY") {
            fetch_anthropic_rate_limits(&api_key).await
        } else {
            Err(anyhow::anyhow!("no Claude credentials found"))
        };

    match claude_result {
        Ok(buckets) => {
            let bucket_count = buckets.len();
            let data = serde_json::json!({ "buckets": buckets }).to_string();
            let now = chrono::Utc::now().timestamp();
            upsert_rate_limit_cache_entry(pg_pool, "claude", "default", &data, now).await;
            tracing::info!("[rate-limit-sync] Claude: {} buckets cached", bucket_count);
            Ok(bucket_count)
        }
        Err(e) => {
            // Telemetry is independent of retry scheduling: a 429 carrying limit headers is
            // cached anyway, so the gate sees the exhaustion. A 429 with no buckets (OAuth)
            // writes nothing.
            match e.downcast_ref::<backoff::ClaudeUsageRateLimited>() {
                Some(limited) => {
                    if !limited.buckets.is_empty() {
                        let data = serde_json::json!({ "buckets": limited.buckets }).to_string();
                        let now = chrono::Utc::now().timestamp();
                        upsert_rate_limit_cache_entry(pg_pool, "claude", "default", &data, now)
                            .await;
                    }
                    // The loop logs 429s with backoff context (WARN, then INFO).
                    tracing::debug!("[rate-limit-sync] Claude rate_limit fetch failed: {e}");
                }
                // Other failures: one WARN shared with forced refreshes.
                None => tracing::warn!("[rate-limit-sync] Claude rate_limit fetch failed: {e}"),
            }
            Err(e)
        }
    }
}

/// Builds the typed 429 error, carrying any pressure buckets the response advertised.
fn claude_usage_rate_limited_error(
    headers: &reqwest::header::HeaderMap,
    buckets: Buckets,
) -> backoff::ClaudeUsageRateLimited {
    let retry_after = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| backoff::parse_retry_after(value, chrono::Utc::now()));
    backoff::ClaudeUsageRateLimited {
        retry_after,
        buckets,
    }
}

/// Maps one `count_tokens` response onto buckets. A 429 keeps its telemetry in the typed error;
/// every other non-2xx is an error too, so the loop reads it as `OtherError` (preserving a 429
/// streak), not an empty success.
fn anthropic_rate_limit_response(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> Result<Buckets, anyhow::Error> {
    let mut buckets = Vec::new();
    for name in ["requests", "tokens"] {
        let key = |field| format!("anthropic-ratelimit-{name}-{field}");
        let Some(limit) = parse_header_i64(headers, &key("limit")) else {
            continue;
        };
        let remaining = parse_header_i64(headers, &key("remaining")).unwrap_or(limit);
        buckets.push(serde_json::json!({
            "name": name,
            "limit": limit,
            "used": limit - remaining,
            "remaining": remaining,
            "reset": parse_header_reset(headers, &key("reset")),
        }));
    }

    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(anyhow::Error::new(claude_usage_rate_limited_error(
            headers, buckets,
        )));
    }
    if !status.is_success() {
        return Err(anyhow::anyhow!("Anthropic count_tokens returned {status}"));
    }
    Ok(buckets)
}

/// Fetch rate limits via the Anthropic count_tokens endpoint (free, no tokens).
async fn fetch_anthropic_rate_limits(api_key: &str) -> Result<Buckets, anyhow::Error> {
    let client = reqwest::Client::new();
    let resp = client
        .post("https://api.anthropic.com/v1/messages/count_tokens")
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .json(&serde_json::json!({
            "model": "claude-haiku-4-5-20251001",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await?;

    anthropic_rate_limit_response(resp.status(), resp.headers())
}

/// Fetch Claude usage via the OAuth API (subscription): 5h/7d utilization.
pub(super) async fn fetch_claude_oauth_usage(token: &str) -> Result<Buckets, anyhow::Error> {
    let client = reqwest::Client::builder()
        .timeout(CLAUDE_RATE_LIMIT_FORCED_REFRESH_TIMEOUT)
        .build()?;
    let resp = client
        .get("https://api.anthropic.com/api/oauth/usage")
        .header("accept", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("user-agent", "agentdesk/1.0.0")
        .send()
        .await?;

    if resp.status() == 429 {
        return Err(anyhow::Error::new(claude_usage_rate_limited_error(
            resp.headers(),
            Vec::new(),
        )));
    }
    if !resp.status().is_success() {
        return Err(anyhow::anyhow!(
            "Claude OAuth usage API returned {}",
            resp.status()
        ));
    }

    let data: serde_json::Value = resp.json().await?;
    Ok(parse_claude_oauth_usage_buckets(&data))
}

fn push_claude_oauth_usage_bucket(
    buckets: &mut Buckets,
    bucket: &serde_json::Value,
    label: &str,
    utilization_field: &str,
) {
    let Some(utilization) = bucket
        .get(utilization_field)
        .and_then(serde_json::Value::as_f64)
    else {
        return;
    };
    let resets_at = bucket
        .get("resets_at")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let limit = 100i64;
    let used = utilization.floor().clamp(0.0, 100.0) as i64;
    let reset_ts = chrono::DateTime::parse_from_rfc3339(resets_at)
        .map(|dt| dt.timestamp())
        .unwrap_or(0);

    buckets.push(serde_json::Value::Object(serde_json::Map::from_iter([
        ("name".into(), label.into()),
        ("limit".into(), limit.into()),
        ("used".into(), used.into()),
        ("remaining".into(), (limit - used).into()),
        ("utilization".into(), utilization.into()),
        ("reset".into(), reset_ts.into()),
    ])));
}

fn parse_claude_oauth_usage_buckets(data: &serde_json::Value) -> Buckets {
    let mut buckets = Vec::new();
    for (key, label) in [("five_hour", "5h"), ("seven_day", "7d")] {
        if let Some(bucket) = data.get(key) {
            push_claude_oauth_usage_bucket(&mut buckets, bucket, label, "utilization");
        }
    }
    if let Some(bucket) = data
        .get("limits")
        .and_then(serde_json::Value::as_array)
        .and_then(|limits| {
            limits.iter().find(|bucket| {
                bucket.get("kind").and_then(serde_json::Value::as_str) == Some("weekly_scoped")
                    && bucket
                        .pointer("/scope/model/display_name")
                        .and_then(serde_json::Value::as_str)
                        == Some("Fable")
                    && bucket
                        .get("percent")
                        .and_then(serde_json::Value::as_f64)
                        .is_some()
            })
        })
    {
        push_claude_oauth_usage_bucket(&mut buckets, bucket, "7d Fable", "percent");
    }
    buckets
}

pub(super) async fn fetch_codex_oauth_usage(token: &str) -> anyhow::Result<Buckets> {
    let client = reqwest::Client::new();
    let resp = client
        .get("https://chatgpt.com/backend-api/codex/usage")
        .header("authorization", format!("Bearer {token}"))
        .header("user-agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .header("accept", "application/json")
        .send()
        .await?;

    if !resp.status().is_success() {
        return Err(anyhow::anyhow!(
            "Codex usage API returned {}",
            resp.status()
        ));
    }

    let data: serde_json::Value = resp.json().await?;
    Ok(parse_codex_oauth_usage_buckets(&data))
}

fn parse_codex_oauth_usage_buckets(data: &serde_json::Value) -> Buckets {
    let mut buckets = Vec::new();

    if let Some(rl) = data.get("rate_limit") {
        for (window_key, default_label) in [("primary_window", "5h"), ("secondary_window", "7d")] {
            if let Some(window) = rl.get(window_key).filter(|window| window.is_object()) {
                let used_percent = measured_quota_percent(window["used_percent"].as_f64());
                let window_seconds = window.get("limit_window_seconds").and_then(|v| v.as_i64());
                let reset_at = window["reset_at"].as_i64().filter(|value| {
                    *value > 0 && chrono::DateTime::from_timestamp(*value, 0).is_some()
                });

                let label = match window_seconds {
                    Some(1..=18_000) => "5h",
                    Some(18_001..=86_400) => "1d",
                    Some(86_401..) => "7d",
                    _ => default_label,
                };

                let limit = 100i64;
                let used = used_percent.map(|value| value.round() as i64);

                buckets.push(serde_json::json!({
                    "name": label,
                    "limit": limit,
                    "used": used,
                    "remaining": used.map(|value| limit - value),
                    "reset": reset_at,
                }));
            }
        }
    }

    buckets
}

async fn fetch_openai_rate_limits(api_key: &str) -> anyhow::Result<Buckets> {
    fetch_openai_rate_limits_from("https://api.openai.com", api_key).await
}

async fn fetch_openai_rate_limits_from(origin: &str, api_key: &str) -> anyhow::Result<Buckets> {
    let response = reqwest::Client::new()
        .get(format!("{origin}/v1/models"))
        .header("authorization", format!("Bearer {api_key}"))
        .send()
        .await?;

    let headers = response.headers();
    let mut buckets = Vec::new();
    for (name, limit_header, remaining_header, reset_header) in [
        (
            "requests",
            "x-ratelimit-limit-requests",
            "x-ratelimit-remaining-requests",
            "x-ratelimit-reset-requests",
        ),
        (
            "tokens",
            "x-ratelimit-limit-tokens",
            "x-ratelimit-remaining-tokens",
            "x-ratelimit-reset-tokens",
        ),
    ] {
        let Some(limit) = parse_header_i64(headers, limit_header) else {
            continue;
        };
        let remaining = parse_header_i64(headers, remaining_header).unwrap_or(limit);
        buckets.push(serde_json::json!({
            "name": name,
            "limit": limit,
            "used": limit - remaining,
            "remaining": remaining,
            "reset": parse_header_reset(headers, reset_header),
        }));
    }
    Ok(buckets)
}

fn parse_header_i64(headers: &reqwest::header::HeaderMap, name: &str) -> Option<i64> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

fn parse_header_reset(headers: &reqwest::header::HeaderMap, name: &str) -> i64 {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| parse_rate_limit_reset_value(s, chrono::Utc::now().timestamp()))
        .unwrap_or(0)
}

fn parse_rate_limit_reset_value(value: &str, now: i64) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.timestamp())
        .or_else(|| parse_rate_limit_duration_seconds(value).map(|seconds| now + seconds))
}

fn parse_rate_limit_duration_seconds(value: &str) -> Option<i64> {
    let input = value.trim();
    if input.is_empty() {
        return None;
    }
    if let Ok(seconds) = input.parse::<i64>() {
        return Some(seconds.max(0));
    }

    let mut total = 0.0_f64;
    let mut number = String::new();
    let mut consumed = false;
    let chars = input.chars().collect::<Vec<_>>();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch.is_ascii_digit() || ch == '.' {
            number.push(ch);
            index += 1;
            continue;
        }
        if number.is_empty() {
            return None;
        }
        let amount = number.parse::<f64>().ok()?;
        number.clear();
        let multiplier = match ch {
            'd' => 86_400.0,
            'h' => 3_600.0,
            'm' => {
                if chars.get(index + 1) == Some(&'s') {
                    index += 1;
                    0.001
                } else {
                    60.0
                }
            }
            's' => 1.0,
            _ => return None,
        };
        total += amount * multiplier;
        consumed = true;
        index += 1;
    }

    if !number.is_empty() || !consumed {
        return None;
    }
    Some(total.ceil().max(0.0) as i64)
}

#[cfg(test)]
mod tests {
    use super::backoff::{ClaudeSyncBackoff, ClaudeSyncOutcome, ClaudeUsageRateLimited};
    use super::{
        anthropic_rate_limit_response, classify_claude_sync_result, claude_tick_should_attempt,
        claude_usage_rate_limited_error, config_uses_antigravity, parse_antigravity_usage,
        parse_claude_oauth_usage_buckets, parse_rate_limit_duration_seconds,
        parse_rate_limit_reset_value,
    };
    use crate::services::provider_usage::{policy, pressure, snapshots};
    use reqwest::{StatusCode, header::HeaderMap};
    use std::time::{Duration, Instant};

    #[test]
    fn tracker_snapshot_preserves_account_windows() {
        super::tracker_snapshot::fixtures::verify_contract();
    }

    fn secs(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    #[test]
    fn antigravity_usage_runs_only_when_an_agent_uses_antigravity() {
        let uses = |agents: &str| {
            let yaml = format!("server: {{port: 41}}\nagents: {agents}");
            config_uses_antigravity(&serde_yaml::from_str(&yaml).unwrap())
        };
        assert!(!uses("[]"));
        assert!(!uses(
            "[{id: a, name: A, provider: claude, channels: {claude: '1'}}, {id: b, name: B, provider: codex}]"
        ));
        assert!(uses("[{id: a, name: A, provider: antigravity}]"));
        assert!(uses("[{id: a, name: A, provider: agy}]"));
        assert!(uses(
            "[{id: a, name: A, provider: claude, channels: {cc: {id: '1', provider: Antigravity}}}]"
        ));
        assert!(uses(
            "[{id: a, name: A, provider: claude, channels: {antigravity: '2'}}]"
        ));
    }

    fn claude_only_host() -> crate::config::snapshot_reader_support::Fixture {
        let fixture = crate::config::snapshot_reader_support::Fixture::new();
        fixture.write("agents: [{id: a, name: A, provider: claude, channels: {claude: '1'}}]");
        fixture
    }

    fn agy_usage_spawns() -> usize {
        let spawns = std::sync::atomic::AtomicUsize::new(0);
        let tick = super::antigravity_usage_tick(|| async {
            spawns.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Vec::new())
        });
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        runtime.unwrap().block_on(tick);
        spawns.into_inner()
    }

    #[test]
    fn org_yaml_antigravity_agent_enables_agy_usage() {
        crate::config::snapshot_reader_support::isolated(|| {
            let host = claude_only_host();
            let org = host.root().join("config/org.yaml");
            let agent = "agents: {ag: {display_name: AG, provider: antigravity}}";
            std::fs::write(
                &org,
                format!("version: 1\n{agent}\nchannels: {{by_id: {{'2': {{agent: ag}}}}}}\n"),
            )
            .unwrap();
            assert_eq!(agy_usage_spawns(), 1);
            let binding = "channels: {by_name: {mappings: {lab: {agent: ag, provider: agy}}}}";
            std::fs::write(
                &org,
                format!("version: 1\nagents: {{ag: {{display_name: AG}}}}\n{binding}\n"),
            )
            .unwrap();
            assert_eq!(agy_usage_spawns(), 1);
        });
    }

    #[test]
    fn claude_codex_only_host_never_spawns_agy() {
        crate::config::snapshot_reader_support::isolated(|| {
            let host = claude_only_host();
            let org = host.root().join("config/org.yaml");
            std::fs::write(
                &org,
                "version: 1\nagents: {cx: {display_name: CX, provider: codex}}\n",
            )
            .unwrap();
            assert_eq!(agy_usage_spawns(), 0);
        });
    }

    #[tokio::test]
    async fn openai_rate_limits_keep_header_bucket_contract() {
        use super::fetch_openai_rate_limits_from;
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use axum::{Router, response::IntoResponse, routing::get};
        use serde_json::json;

        let listener = await_within(tokio::net::TcpListener::bind("127.0.0.1:0"), WAIT_CAP)
            .await
            .unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/v1/models",
            get(|headers: HeaderMap| async move {
                match headers[reqwest::header::AUTHORIZATION].to_str().unwrap() {
                    "Bearer with-limits" => [
                        ("x-ratelimit-limit-tokens", "1000"),
                        ("x-ratelimit-limit-requests", "60"),
                        ("x-ratelimit-remaining-requests", "42"),
                        ("x-ratelimit-reset-requests", "2000-01-01T00:00:00Z"),
                    ]
                    .into_response(),
                    "Bearer without-limits" => {
                        [("x-ratelimit-remaining-requests", "42")].into_response()
                    }
                    _ => panic!("unexpected bearer authorization"),
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        for (api_key, expected) in [
            (
                "with-limits",
                vec![
                    json!({"name":"requests", "limit":60, "used":18, "remaining":42, "reset":946_684_800}),
                    json!({"name":"tokens", "limit":1000, "used":0, "remaining":1000, "reset":0}),
                ],
            ),
            ("without-limits", vec![]),
        ] {
            let buckets = await_within(fetch_openai_rate_limits_from(&origin, api_key), WAIT_CAP)
                .await
                .unwrap();
            assert_eq!(buckets, expected, "{api_key}");
        }

        server.abort();
        assert!(
            await_within(server, WAIT_CAP)
                .await
                .unwrap_err()
                .is_cancelled()
        );
    }

    #[test]
    fn codex_oauth_usage_keeps_window_bucket_contract() {
        use super::parse_codex_oauth_usage_buckets;
        use serde_json::json;

        let cases = [
            (
                "inclusive 5h and 1d boundaries",
                json!({"rate_limit": {
                    "primary_window": {"limit_window_seconds": 18000, "used_percent": 12.49, "reset_at": 1000},
                    "secondary_window": {"limit_window_seconds": 86400, "used_percent": 12.5, "reset_at": 2000}
                }}),
                vec![
                    json!({"name":"5h","limit":100,"used":12,"remaining":88,"reset":1000}),
                    json!({"name":"1d","limit":100,"used":13,"remaining":87,"reset":2000}),
                ],
            ),
            (
                "one second past each boundary in response order",
                json!({"rate_limit": {
                    "primary_window": {"limit_window_seconds": 86401, "used_percent": 99.5, "reset_at": 3000},
                    "secondary_window": {"limit_window_seconds": 18001, "used_percent": 0.49, "reset_at": 4000}
                }}),
                vec![
                    json!({"name":"7d","limit":100,"used":100,"remaining":0,"reset":3000}),
                    json!({"name":"1d","limit":100,"used":0,"remaining":100,"reset":4000}),
                ],
            ),
            (
                "missing and nonnumeric window fields",
                json!({"rate_limit": {
                    "primary_window": {},
                    "secondary_window": {"limit_window_seconds": "86401", "used_percent": "25", "reset_at": null}
                }}),
                vec![
                    json!({"name":"5h","limit":100,"used":null,"remaining":null,"reset":null}),
                    json!({"name":"7d","limit":100,"used":null,"remaining":null,"reset":null}),
                ],
            ),
            (
                "measured zero and unset reset",
                json!({"rate_limit": {
                    "primary_window": {"limit_window_seconds": 18000, "used_percent": 0, "reset_at": 1796342400},
                    "secondary_window": {"limit_window_seconds": 604800, "reset_at": 0}
                }}),
                vec![
                    json!({"name":"5h","limit":100,"used":0,"remaining":100,"reset":1796342400}),
                    json!({"name":"7d","limit":100,"used":null,"remaining":null,"reset":null}),
                ],
            ),
            ("missing rate_limit", json!({}), vec![]),
        ];

        for (case, response, expected) in cases {
            assert_eq!(
                parse_codex_oauth_usage_buckets(&response),
                expected,
                "{case}"
            );
        }
    }

    #[test]
    fn parses_antigravity_usage_windows() {
        let buckets = parse_antigravity_usage(br#"{
            "status": "SUCCESS",
            "command": {"name": "usage", "data": {"groups": [
                {"buckets": [
                    {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.871,"reset_time":"2000-01-01T00:00:00Z"},
                    {"id":"gemini-5h","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}
                ]},
                {"buckets": [
                    {"id":"3p-weekly","window":"weekly","remaining_fraction":0.501,"reset_time":"2000-01-01T01:00:00+01:00"},
                    {"id":"3p-5h","window":"5h","remaining_fraction":0,"reset_time":"2000-01-01T00:01:00Z"}
                ]}
            ]}}
        }"#).unwrap();
        assert_eq!(
            buckets,
            vec![
                serde_json::json!({"name":"7d Gemini","limit":100,"used":13,"remaining":87,"reset":946_684_800}),
                serde_json::json!({"name":"5h Gemini","limit":100,"used":0,"remaining":100,"reset":0}),
                serde_json::json!({"name":"7d Claude·GPT","limit":100,"used":50,"remaining":50,"reset":946_684_800}),
                serde_json::json!({"name":"5h Claude·GPT","limit":100,"used":100,"remaining":0,"reset":946_684_860}),
            ]
        );
    }

    #[test]
    fn antigravity_mixed_resets_preserve_gemini_windows() {
        use serde_json::json;

        let buckets = parse_antigravity_usage(br#"{
            "command":{"data":{"groups":[
                {"buckets":[
                    {"id":"3p-weekly","remaining_fraction":1},
                    {"id":"3p-5h","remaining_fraction":1,"reset_time":""}
                ]},
                {"buckets":[
                    {"id":"gemini-5h","remaining_fraction":1,"reset_time":null},
                    {"id":"gemini-weekly","remaining_fraction":0.30,"reset_time":"2026-12-20T14:07:00Z"}
                ]}
            ]}}
        }"#).unwrap();
        assert_eq!(
            buckets,
            vec![
                json!({"name":"7d Claude·GPT","limit":100,"used":0,"remaining":100,"reset":null}),
                json!({"name":"5h Claude·GPT","limit":100,"used":0,"remaining":100,"reset":null}),
                json!({"name":"5h Gemini","limit":100,"used":0,"remaining":100,"reset":null}),
                json!({"name":"7d Gemini","limit":100,"used":70,"remaining":30,"reset":1_797_775_620}),
            ]
        );
    }

    #[test]
    fn antigravity_unusable_fraction_blanks_only_its_own_window() {
        use serde_json::json;

        for fraction in [None, Some(json!(null)), Some(json!(-0.1)), Some(json!(1.1))] {
            let mut payload = json!({"command":{"data":{"groups":[
                {"buckets":[
                    {"id":"gemini-weekly","remaining_fraction":0.76},
                    {"id":"gemini-5h","reset_time":"2000-01-01T00:00:00Z"}
                ]},
                {"buckets":[
                    {"id":"3p-weekly","remaining_fraction":0.5},
                    {"id":"3p-5h","remaining_fraction":0}
                ]}
            ]}}});
            if let Some(fraction) = &fraction {
                payload["command"]["data"]["groups"][0]["buckets"][1]["remaining_fraction"] =
                    fraction.clone();
            }
            let buckets = parse_antigravity_usage(&serde_json::to_vec(&payload).unwrap());
            assert_eq!(
                buckets.unwrap(),
                vec![
                    json!({"name":"7d Gemini","limit":100,"used":24,"remaining":76,"reset":null}),
                    json!({"name":"5h Gemini","limit":100,"used":null,"remaining":null,"reset":946_684_800}),
                    json!({"name":"7d Claude·GPT","limit":100,"used":50,"remaining":50,"reset":null}),
                    json!({"name":"5h Claude·GPT","limit":100,"used":100,"remaining":0,"reset":null}),
                ],
                "remaining_fraction={fraction:?}"
            );
        }
    }

    #[test]
    fn antigravity_reset_is_optional_but_must_be_a_timestamp_when_present() {
        use serde_json::json;

        for (reset, valid) in [
            (json!(null), true),
            (json!(""), true),
            (json!("invalid"), false),
            (json!(123), false),
        ] {
            let payload = json!({"command":{"data":{"groups":[{"buckets":[
                {"id":"gemini-5h","remaining_fraction":1,"reset_time":reset}
            ]}]}}});
            assert_eq!(
                parse_antigravity_usage(&serde_json::to_vec(&payload).unwrap()).is_ok(),
                valid
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agy_footer_shows_collected_gemini_quota_only_when_usage_footer_on_pg() {
        use super::cache_antigravity_usage;
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::discord::runtime_store::usage_footer;
        use crate::services::provider::ProviderKind;
        use crate::services::provider_auth_profile::ProviderAuthOverlay;
        use crate::services::tui_o::writer::agy_delivery::footer_quota;
        use crate::services::turn_summary_line::{Footer, Outcome, render};
        use serde_json::json;

        const CHANNEL: u64 = 9_628_001;
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let reset = (chrono::Utc::now() + chrono::Duration::hours(3)).to_rfc3339();
        let usage = json!({"command":{"data":{"groups":[{"buckets":[
            {"id":"gemini-5h","remaining_fraction":0.88,"reset_time":reset},
            {"id":"gemini-weekly","remaining_fraction":0.76,"reset_time":reset}
        ]}]}}});
        let buckets = parse_antigravity_usage(&serde_json::to_vec(&usage).unwrap());
        cache_antigravity_usage(&pool, buckets).await.unwrap();

        let default = ProviderAuthOverlay::default_for(ProviderKind::Antigravity);
        let mut named = default.clone();
        named.profile_id = "agy-second".into();
        for (enabled, overlay, shown) in [
            (true, &default, true),
            (false, &default, false),
            (true, &named, false),
        ] {
            usage_footer::update(Some(&pool), CHANNEL, Some(enabled))
                .await
                .unwrap();
            let quota = footer_quota(
                &pool,
                CHANNEL,
                overlay,
                Some("gemini-3.8-pro"),
                chrono::Utc::now(),
            )
            .await;
            let footer = render(
                Outcome::Completed,
                Footer {
                    elapsed_ms: Some(1000),
                    quota,
                    ..Footer::default()
                },
            );
            assert_eq!(
                footer.contains("\n-# 5h 12% · 7d 24% ("),
                shown,
                "usage_footer={enabled} profile={} footer={footer}",
                overlay.profile_id
            );
        }
        db.drop().await;
    }

    #[tokio::test]
    async fn a_thread_follows_its_parents_usage_footer_until_it_has_its_own_pg() {
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::channel_roles::config_projection::remember_thread_parent;
        use crate::services::discord::runtime_store::usage_footer;
        use poise::serenity_prelude::ChannelId;

        let _live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let install = |inherit: bool| {
            let yaml = format!(
                "server: {{}}\nagents:\n  - id: lane\n    name: Lane\n    provider: codex\n    channels:\n      codex: {{id: '10926011', thread_inherit: {inherit}}}\n"
            );
            crate::config_live_reload::install(serde_yaml::from_str(&yaml).unwrap());
        };
        let (parent, thread) = (10_926_011, 10_926_012);
        remember_thread_parent(ChannelId::new(thread), ChannelId::new(parent));
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        install(true);
        usage_footer::update(Some(&pool), parent, Some(false))
            .await
            .unwrap();
        assert!(!usage_footer::enabled(Some(&pool), thread).await);
        install(false);
        assert!(usage_footer::enabled(Some(&pool), thread).await);
        install(true);
        assert_eq!(
            usage_footer::update(Some(&pool), thread, None).await,
            Ok(true)
        );
        assert!(usage_footer::enabled(Some(&pool), thread).await);
        assert!(!usage_footer::enabled(Some(&pool), parent).await);
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_cli_errors_preserve_cached_usage_pg() {
        use super::{cache_antigravity_usage, fetch_antigravity_usage};
        use crate::db::test_postgres_db::TestPostgresDb;
        use std::process::Command;

        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let cached =
            r#"{"buckets":[{"name":"5h","limit":100,"used":20,"remaining":80,"reset":2000}]}"#;
        sqlx::query(
            "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
             VALUES ('antigravity', 'default', $1, 1000),
                    ('claude', 'default', $1, 1000), ('codex', 'default', $1, 1000)",
        )
        .bind(cached)
        .execute(&pool)
        .await
        .unwrap();

        let temp = tempfile::tempdir().unwrap();
        let missing = Command::new(temp.path().join("agy"));
        let shell = |script: &str| {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            command
        };
        for (command, timeout, expected_error) in [
            (missing, secs(5), "could not execute agy usage"),
            (shell("exit 2"), secs(5), "agy usage exited with"),
            (shell("printf invalid"), secs(5), "invalid agy usage JSON"),
            (
                shell("exec sleep 60"),
                Duration::from_millis(50),
                "agy usage timed out",
            ),
        ] {
            let error = fetch_antigravity_usage(command, timeout).await.unwrap_err();
            assert!(error.to_string().contains(expected_error), "{error:#}");
            assert!(cache_antigravity_usage(&pool, Err(error)).await.is_err());

            let rows: Vec<(String, String, String, i64)> = sqlx::query_as(
                "SELECT provider, profile_id, data, fetched_at FROM rate_limit_cache
                 ORDER BY provider, profile_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            let expected: [(String, String, String, i64); 3] = ["antigravity", "claude", "codex"]
                .map(|provider| (provider.into(), "default".into(), cached.into(), 1000));
            assert_eq!(rows, expected, "{expected_error}");
        }
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn antigravity_success_updates_cached_usage_pg() {
        use super::cache_antigravity_usage;
        use crate::db::test_postgres_db::TestPostgresDb;

        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
             VALUES ('antigravity', 'default', $1, 1000)",
        )
        .bind(r#"{"buckets":[]}"#)
        .execute(&pool)
        .await
        .unwrap();

        let buckets = vec![serde_json::json!({
            "name": "5h Gemini", "limit": 100, "used": 90, "remaining": 10, "reset": 2000,
        })];
        let expected = serde_json::json!({"buckets": buckets});
        cache_antigravity_usage(&pool, Ok(buckets)).await.unwrap();

        let (data, fetched_at): (String, i64) = sqlx::query_as(
            "SELECT data, fetched_at FROM rate_limit_cache
             WHERE provider = 'antigravity' AND profile_id = 'default'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&data).unwrap(),
            expected
        );
        assert!(fetched_at > 1000);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn codex_footer_uses_shared_quota_on_follower_pg() {
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::provider::ProviderKind;
        use crate::services::provider_auth_profile::ProviderAuthOverlay;
        use crate::services::turn_summary_line::quota::{
            Selected, publish, record_launch, snapshot,
        };
        use crate::services::turn_summary_line::{Footer, Outcome, render};

        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let now = chrono::Utc::now().timestamp();
        let data = |five: u8, seven: u8| {
            serde_json::json!({"buckets": [
                {"name": "5h", "used": five, "limit": 100, "reset": now + 18_000},
                {"name": "7d", "used": seven, "limit": 100, "reset": now + 604_800},
            ]})
            .to_string()
        };
        let profiles = [
            (
                8_734_001,
                "i8734-follower-selected",
                Some((data(15, 38), now)),
            ),
            (8_734_002, "i8734-follower-missing", None),
            (
                8_734_003,
                "i8734-follower-expired",
                Some((data(55, 66), now - 16 * 60)),
            ),
            (
                8_734_004,
                "i8734-follower-newer-held",
                Some((data(91, 92), now - 60)),
            ),
        ];
        for (channel, profile, row) in &profiles {
            let mut overlay = ProviderAuthOverlay::default_for(ProviderKind::Codex);
            overlay.profile_id = (*profile).into();
            record_launch(Some(*channel), overlay).unwrap();
            if let Some((data, fetched_at)) = row {
                sqlx::query(
                    "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
                     VALUES ('codex', $1, $2, $3)",
                )
                .bind(profile)
                .bind(data)
                .bind(fetched_at)
                .execute(&pool)
                .await
                .unwrap();
            }
        }
        sqlx::query(
            "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
             VALUES ('codex', 'i8734-follower-other', $1, $2)",
        )
        .bind(data(77, 88))
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        publish("codex", "i8734-follower-newer-held", &data(21, 42), now);
        let started = chrono::Utc::now();
        let footer = |channel: u64| {
            snapshot(
                "codex",
                channel,
                Some(Selected::Before(started)),
                None,
                None,
                true,
            )
            .quota
            .map(|quota| {
                render(
                    Outcome::Completed,
                    Footer {
                        elapsed_ms: Some(2_000),
                        quota: Some(quota),
                        ..Footer::default()
                    },
                )
            })
        };
        assert_eq!(footer(8_734_001), None);

        crate::services::turn_summary_line::quota::publish_shared_profile_quotas(&pool)
            .await
            .unwrap();

        let selected = footer(8_734_001).expect("selected profile quota from shared cache");
        assert!(selected.contains("\n-# 5h 15% ("), "{selected}");
        assert!(selected.contains(" · 7d 38% ("), "{selected}");
        assert!(
            !selected.contains("77%") && !selected.contains("88%"),
            "{selected}"
        );
        assert_eq!(footer(8_734_002), None);
        assert_eq!(footer(8_734_003), None);
        let held = footer(8_734_004).expect("newer in-memory quota");
        assert!(held.contains("5h 21%") && held.contains("7d 42%"), "{held}");
        pool.close().await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_footer_uses_shared_quota_after_restart_and_429_pg() {
        use super::super::rate_limit_profiles::cache_named_profile_result;
        use crate::config::TestRuntimeRootGuard;
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::tmux_common::write_claude_session_auth;
        use crate::services::tui_o::shadow::{CapturedRecord, IDENTITY_VERSION, ShadowProvider};
        use crate::services::tui_o::writer::pieces::{Derived, SummaryInputs, UnitDeriver};
        use crate::services::turn_summary_line::quota::publish;
        use crate::services::turn_summary_line::quota::restore_profile_quotas_on_startup;
        use serde_json::{Value, json};

        let root = TestRuntimeRootGuard::with_isolated_config();
        let _tmp = root.set_value("TMPDIR", root.path().to_str().unwrap());
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let id = uuid::Uuid::new_v4();
        let session = id.to_string();
        let logical = format!("quota-restart-{id}");
        let fresh = format!("quota-fresh-{id}");
        let expired = format!("quota-expired-{id}");
        let missing = format!("quota-missing-{id}");
        let held = format!("quota-held-{id}");
        let codex = format!("quota-codex-{id}");
        let now = chrono::Utc::now().timestamp();
        let data = |used: u8| {
            serde_json::json!({"buckets":[
                {"name":"5h","used":used,"limit":100,"reset":now + 18_000},
                {"name":"7d","used":used + 1,"limit":100,"reset":now + 604_800}
            ]})
            .to_string()
        };
        for (provider, profile, used, age) in [
            ("claude", &fresh, 13, 30),
            ("claude", &expired, 62, 901),
            ("claude", &held, 83, 60),
            ("codex", &codex, 91, 0),
        ] {
            sqlx::query("INSERT INTO rate_limit_cache (provider,profile_id,data,fetched_at) VALUES ($1,$2,$3,$4)")
                .bind(provider).bind(profile).bind(data(used)).bind(now - age)
                .execute(&pool).await.unwrap();
        }
        write_claude_session_auth(&logical, &session, &fresh).unwrap();
        let restarted_footer = || {
            let at = chrono::Utc::now();
            let answer = uuid::Uuid::new_v4().to_string();
            let mut deriver = UnitDeriver::new(8_734_099, ShadowProvider::Claude)
                .with_turn_summary(SummaryInputs {
                    turn_marks: Default::default(),
                    disposed: Default::default(),
                    context_window: None,
                });
            let mut derive = |value: Value| {
                deriver.derive_with_session(
                    &CapturedRecord {
                        start: 0,
                        end: 1,
                        line: serde_json::to_vec(&value).unwrap(),
                    },
                    IDENTITY_VERSION,
                    || Some(logical.clone()),
                )
            };
            derive(
                json!({"type":"user","sessionId":session,"timestamp":at.to_rfc3339(),"message":{"content":"request"}}),
            );
            derive(
                json!({"type":"assistant","sessionId":session,"timestamp":at.to_rfc3339(),"uuid":answer,"apiBlockIndex":0,"message":{"id":answer,"content":[{"type":"text","text":"answer"}]}}),
            );
            let terminal = derive(
                json!({"type":"system","subtype":"stop_hook_summary","sessionId":session,"timestamp":(at+chrono::Duration::seconds(1)).to_rfc3339()}),
            );
            let [Derived::Piece(footer)] = terminal.as_slice() else {
                panic!("{terminal:?}")
            };
            footer.payload.clone()
        };
        publish("claude", &fresh, &data(13), now - 30);
        assert!(restarted_footer().contains("5h 13%"));
        publish("claude", &fresh, "{}", now - 30);
        pool.close().await;
        let pool = db.connect_and_migrate().await;
        assert!(!restarted_footer().contains("5h"));
        let error = claude_usage_rate_limited_error(&HeaderMap::new(), vec![]);
        cache_named_profile_result(&pool, "claude", &fresh, Err(error.into()), now).await;
        let stored: (String, i64) = sqlx::query_as("SELECT data,fetched_at FROM rate_limit_cache WHERE provider='claude' AND profile_id=$1")
            .bind(&fresh).fetch_one(&pool).await.unwrap();
        assert_eq!(stored, (data(13), now - 30));
        publish("claude", &held, &data(21), now);
        restore_profile_quotas_on_startup(&pool).await;
        let restored = restarted_footer();
        assert!(
            restored.contains("5h 13%") && restored.contains("7d 14%"),
            "{restored}"
        );
        for profile in [&expired, &missing, &codex] {
            write_claude_session_auth(&logical, &session, profile).unwrap();
            assert!(!restarted_footer().contains("5h"), "{profile}");
        }
        write_claude_session_auth(&logical, &session, &held).unwrap();
        assert!(restarted_footer().contains("5h 21%"));
        write_claude_session_auth(&logical, "successor", &fresh).unwrap();
        assert!(!restarted_footer().contains("5h"));
        write_claude_session_auth(&logical, &session, "default").unwrap();
        assert!(!restarted_footer().contains("5h"));
        pool.close().await;
        restore_profile_quotas_on_startup(&pool).await;
        db.drop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_footer_recovers_bound_profile_after_writer_restart_pg() {
        use crate::config::{TestEnvVarGuard, TestRuntimeRootGuard};
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::provider::ProviderKind;
        use crate::services::provider_auth_profile::{
            codex_profile_for_sessions, extra_account_home, queries,
        };
        use crate::services::tui_o::shadow::{ShadowProvider, binding_reader::source_id_for};
        use crate::services::tui_o::store::InitSource;
        use crate::services::tui_o::writer::{
            binding::BindingLog,
            deliver::Step,
            pieces::SummaryInputs,
            rotation::Sources,
            test_support::{Harness, codex_summary_deriver},
        };
        use crate::services::tui_prompt_dedupe::{
            binding_context::PreparedIncarnation, binding_events as p5,
        };
        use crate::services::turn_summary_line::quota::publish;
        use serde_json::json;
        use sha2::{Digest, Sha256};
        use std::{collections::VecDeque, fs, sync::Arc};

        const CHANNEL: u64 = 8_734_200;
        const A: &str = "footer-restart-bound";
        const B: &str = "footer-restart-configured";
        const EXPIRED: &str = "footer-restart-expired";
        let root = TestRuntimeRootGuard::new();
        let _config = TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
        let home = root.path().canonicalize().unwrap();
        let _home = TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        struct RestoreBindingRoot;
        impl Drop for RestoreBindingRoot {
            fn drop(&mut self) {
                p5::set_test_root(None);
            }
        }
        let _binding_root = RestoreBindingRoot;
        p5::set_test_root(Some(root.path()));
        let current_home = extra_account_home(&ProviderKind::Codex, B).unwrap();
        fs::create_dir_all(&current_home).unwrap();
        let org = crate::runtime_layout::org_schema_path(root.path());
        fs::create_dir_all(org.parent().unwrap()).unwrap();
        let schema = json!({"version":1, "agents":{"cx":{"display_name":"CX","provider":"codex"}},
            "channels":{"by_id":{(CHANNEL.to_string()):{"agent":"cx","auth_profile":B}}},
            "provider_auth_profiles":{(B):{"provider":"codex","home":current_home}}});
        fs::write(org, serde_yaml::to_string(&schema).unwrap()).unwrap();
        assert!(queries::list_profile_bindings().iter().any(|binding| {
            binding.channel_id.as_deref() == Some(CHANNEL.to_string().as_str())
                && binding.profile_id == B
        }));
        let now = chrono::Utc::now();
        for (profile, used, age) in [
            (A, 13, 0),
            (B, 82, 0),
            (EXPIRED, 34, 960),
            ("default", 91, 0),
        ] {
            let data = json!({"buckets":[
                {"name":"5h","used":used,"limit":100,"reset":now.timestamp()+18_000},
                {"name":"7d","used":used+1,"limit":100,"reset":now.timestamp()+604_800}
            ]});
            sqlx::query("INSERT INTO rate_limit_cache (provider,profile_id,data,fetched_at) VALUES ('codex',$1,$2,$3)")
                .bind(profile).bind(data.to_string()).bind(now.timestamp()-age).execute(&pool).await.unwrap();
        }
        struct ClearDefaultQuota(i64);
        impl Drop for ClearDefaultQuota {
            fn drop(&mut self) {
                publish("codex", "default", "{}", self.0);
            }
        }
        let _clear_default_quota = ClearDefaultQuota(now.timestamp());
        crate::services::turn_summary_line::quota::publish_shared_profile_quotas(&pool)
            .await
            .unwrap();
        for (index, (case, profile, expected)) in [
            ("bound", A, Some((13, 14))),
            ("default-home", "default", Some((91, 92))),
            ("restarted", A, Some((13, 14))),
            ("other-nonce", A, None),
            ("foreign-root", A, None),
            ("ambiguous", A, None),
            ("expired", EXPIRED, None),
            ("missing-row", "footer-restart-missing", None),
            ("custom-codex-home", "", None),
        ]
        .into_iter()
        .enumerate()
        {
            let channel = CHANNEL + index as u64;
            let home = match profile {
                "" => home.join("custom"),
                "default" => home.join(".codex"),
                _ => extra_account_home(&ProviderKind::Codex, profile).unwrap(),
            };
            let sessions = home.join("sessions");
            fs::create_dir_all(&sessions).unwrap();
            let id = uuid::Uuid::new_v4().to_string();
            let path = sessions.join(format!("rollout-{id}.jsonl"));
            let bound_root = if case == "foreign-root" {
                current_home.join("sessions")
            } else {
                sessions
            };
            let context = PreparedIncarnation::prepare_at(
                "codex",
                &id,
                Some(channel),
                None,
                false,
                Some(bound_root),
            )
            .unwrap()
            .context;
            let at = chrono::Utc::now();
            let rows = [
                json!({"type":"session_meta","payload":{"id":id,"source":"cli"}}),
                json!({"type":"event_msg","timestamp":at,"payload":{"type":"task_started","turn_id":"turn-one"}}),
                json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":"answer1","content":[{"type":"output_text","text":"answer"}]}}),
                json!({"type":"event_msg","timestamp":at+chrono::Duration::seconds(1),"payload":{"type":"task_complete","turn_id":"turn-one"}}),
            ];
            fs::write(&path, rows.map(|row| format!("{row}\n")).concat()).unwrap();
            let source = source_id_for(&id, &path).unwrap();
            let mut event = json!({"seq":1, "channel_id":channel, "provider":"codex",
                "tmux_session":context.tmux_session, "execution_nonce":context.execution_nonce,
                "new":{"source":source}, "cause":"startup",
                "evidence":{"hook_event":"session_start","received_at":at}, "committed_at":at});
            let other_nonce = || uuid::Uuid::new_v4().simple().to_string();
            if matches!(case, "other-nonce" | "restarted") {
                event["execution_nonce"] = json!(other_nonce());
            }
            let mut log = format!("{event}\n");
            let rebound = matches!(case, "ambiguous" | "restarted");
            if rebound {
                event["seq"] = json!(2);
                event["execution_nonce"] = if case == "restarted" {
                    json!(context.execution_nonce)
                } else {
                    json!(other_nonce())
                };
                event["cause"] = json!("resume");
                log.push_str(&format!("{event}\n"));
            }
            let log_path = p5::log_path(channel).unwrap().unwrap();
            fs::create_dir_all(log_path.parent().unwrap()).unwrap();
            fs::write(log_path, log).unwrap();
            let harness = Harness::build_channel(channel, |_| {
                vec![InitSource {
                    source_id: source,
                    delivery_start: 0,
                    prefix_hash: hex::encode(Sha256::digest([])),
                }]
            });
            harness.gate.acquired();
            harness
                .channel()
                .set_binding_checkpoint(if rebound { 2 } else { 1 })
                .unwrap();
            let mut writer = harness.writer();
            let provider = ShadowProvider::Codex;
            let mut sources = Sources::new(channel, provider, Arc::new(BindingLog));
            let mut deriver = codex_summary_deriver(
                channel,
                SummaryInputs {
                    turn_marks: Default::default(),
                    disposed: Default::default(),
                    context_window: None,
                },
                codex_profile_for_sessions,
                queries::codex_subscription_profile,
            );
            let mut owed = VecDeque::new();
            sources
                .resume(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            sources
                .capture(&mut writer, &mut deriver, &mut owed)
                .unwrap();
            for work in owed {
                assert_eq!(writer.deliver(&work).await, Step::Done, "{case}");
            }
            let posts = harness.port.posts();
            assert_eq!(posts.len(), 2, "{case}: {posts:?}");
            let quota = posts[1].split_once("\n-# ").map(|(_, windows)| windows);
            assert_eq!(quota.is_some(), expected.is_some(), "{case}: {posts:?}");
            if let Some((five, seven)) = expected {
                let windows = quota.unwrap();
                assert!(
                    windows.starts_with(&format!("5h {five}% ("))
                        && windows.contains(&format!(" · 7d {seven}% (")),
                    "{case}: {windows}"
                );
            }
        }
        pool.close().await;
        db.drop().await;
    }

    fn rate_limited(retry_after: Option<Duration>) -> anyhow::Error {
        let buckets = Vec::new();
        anyhow::Error::new(ClaudeUsageRateLimited {
            retry_after,
            buckets,
        })
    }

    #[test]
    fn classifies_claude_sync_results_for_backoff() {
        let classify = |result| classify_claude_sync_result(&result);
        let after = |retry_after| ClaudeSyncOutcome::RateLimited { retry_after };
        assert_eq!(classify(Ok(2)), ClaudeSyncOutcome::Success);
        assert_eq!(
            classify(Err(anyhow::anyhow!("no Claude credentials found"))),
            ClaudeSyncOutcome::OtherError
        );
        let held = secs(90);
        assert_eq!(classify(Err(rate_limited(Some(held)))), after(Some(held)));
        // Context wrapping must not hide the typed 429.
        let wrapped = rate_limited(None).context("forced refresh");
        assert_eq!(classify(Err(wrapped)), after(None));
    }

    #[test]
    fn api_key_429_keeps_pressure_buckets_and_the_backoff_streak() {
        // An exhausted requests bucket, with no readable reset. Its telemetry
        // has to ride along inside the typed error.
        let mut headers = HeaderMap::new();
        headers.insert("anthropic-ratelimit-requests-limit", "100".parse().unwrap());
        let zero = "0".parse().expect("valid header value");
        headers.insert("anthropic-ratelimit-requests-remaining", zero);
        headers.insert(reqwest::header::RETRY_AFTER, "600".parse().unwrap());
        let error = anthropic_rate_limit_response(StatusCode::TOO_MANY_REQUESTS, &headers)
            .expect_err("a 429 must still schedule a retry");
        let limited = error
            .downcast_ref::<ClaudeUsageRateLimited>()
            .expect("429 is the typed rate-limit error");
        assert_eq!(limited.buckets.len(), 1);
        assert_eq!(limited.buckets[0]["used"], 100);
        assert_eq!(limited.buckets[0]["remaining"], 0);
        // A 429 without the header leaves the delay to the ladder.
        assert_eq!(limited.retry_after, Some(secs(600)));
        let no_header = claude_usage_rate_limited_error(&HeaderMap::new(), Vec::new());
        assert_eq!(no_header.retry_after, None);

        // 429 -> 500 -> 429: the 500 must not read as a successful sync (which
        // would reset the ladder), so the last 429 has to resume at 240 s.
        headers.remove(reqwest::header::RETRY_AFTER);
        let mut backoff = ClaudeSyncBackoff::new(secs(120), secs(1800));
        let t0 = Instant::now();
        for (status, at, delay) in [
            (StatusCode::TOO_MANY_REQUESTS, 0, 120),
            (StatusCode::INTERNAL_SERVER_ERROR, 120, 120),
            (StatusCode::TOO_MANY_REQUESTS, 240, 240),
        ] {
            let synced = anthropic_rate_limit_response(status, &headers).map(|b| b.len());
            let recorded = backoff.record(classify_claude_sync_result(&synced), t0 + secs(at));
            assert_eq!(recorded, secs(delay), "{status} at {at}s");
        }
        assert_eq!(backoff.consecutive_rate_limits(), 2);
    }

    /// One cached Claude row, as the gate parses it (`used` is the percent).
    fn cached(used: i64, reset: i64, fetched_at: i64) -> pressure::ProviderPressureSnapshot {
        let payload = serde_json::json!({
            "provider": "claude",
            "buckets": [{"name": "5h", "limit": 100, "used": used, "reset": reset}],
            "fetched_at": fetched_at,
        });
        let parsed = pressure::snapshot_from_provider_payload(&payload);
        parsed.expect("claude row").1
    }

    /// r5 regression: while the cached row still defers dispatch, no tick spacing may push the
    /// next Claude attempt past the base cadence — an OAuth 429 streak included, since it caches
    /// nothing and can only be re-observed by trying. With no pressure the 30-minute ladder
    /// stands, and an unreadable runtime-config counts as pressure.
    #[test]
    fn pressure_keeps_the_base_cadence_whatever_the_tick_spacing() {
        let now = 1_000_000_i64;
        let limited = |after: Option<u64>| ClaudeSyncOutcome::RateLimited {
            retry_after: after.map(secs),
        };
        let defers = |row: &pressure::ProviderPressureSnapshot, danger, at| {
            snapshots::is_deferring_snapshot(Some(row), danger, at)
        };
        // Wake-ups are irregular (the loop sleeps `base` *after* the other providers' fetches),
        // so 310 and 620 outrun any fixed slack; the OAuth row caches nothing, so it ages past
        // the 600 s window and still must be re-observed. Row 2's wake-ups sit *off* the
        // 120/240/480 ladder on purpose — 300 and 360 fall inside the hold a surviving ladder
        // would impose, so they fire only because the floor drops it. (row, `Retry-After`,
        // wake-ups — all of which must fetch)
        for (row, first, ticks) in [
            (
                cached(100, now + 3600, now),
                Some(1800_u64),
                vec![120_i64, 159, 310, 620],
            ),
            (
                cached(100, now + 3600, now - 300),
                None,
                vec![120, 240, 300, 360],
            ),
        ] {
            let mut backoff = ClaudeSyncBackoff::new(secs(120), secs(1800));
            let t0 = Instant::now();
            if let Some(after) = first {
                assert_eq!(backoff.record(limited(Some(after)), t0), secs(after));
            }
            let mut fired = Vec::new();
            for tick in &ticks {
                let at = t0 + secs(*tick as u64);
                if defers(&row, Some(100), now + tick) {
                    backoff.release_hold();
                }
                if backoff.should_attempt(at) {
                    fired.push(*tick);
                    backoff.record(limited(None), at);
                }
            }
            assert_eq!(fired, ticks, "row fetched at {}", row.fetched_at);
        }

        // No pressure: the 30-minute hold stands. An unreadable config does not.
        let calm = cached(40, now + 3600, now);
        let mut backoff = ClaudeSyncBackoff::new(secs(120), secs(1800));
        let t0 = Instant::now();
        assert_eq!(backoff.record(limited(Some(1800)), t0), secs(1800));
        for tick in [120_i64, 1799] {
            assert!(!defers(&calm, Some(100), now + tick));
            assert!(!backoff.should_attempt(t0 + secs(tick as u64)));
        }
        assert!(defers(&calm, None, now));
        assert!(backoff.should_attempt(t0 + secs(1800)));
    }

    /// r5 follow-up: the threshold the tick feeds the predicate is the gate's
    /// EFFECTIVE one — the persisted runtime-config the activation path
    /// resolves, not the YAML accessor — and the persisted staleness window is
    /// deliberately not one of the predicate's inputs.
    #[tokio::test]
    async fn effective_config_comes_from_the_persisted_runtime_overrides() {
        let now = 1_000_000_i64;
        let persisted = |raw: &str| {
            let value: serde_json::Value = serde_json::from_str(raw).expect("runtime-config");
            policy::persisted_runtime_overrides(Some(&value))
        };
        let defers = |row: &pressure::ProviderPressureSnapshot, danger| {
            snapshots::is_deferring_snapshot(Some(row), danger, now)
        };
        // Persisting danger 95 makes 97 % pressure; the YAML default of 100
        // does not, so reading the persisted row is what keeps the floor alive.
        let (_enabled, danger, stale) =
            persisted(r#"{"dispatchRateLimitGateDangerPct": 95, "rateLimitStaleSec": 300}"#);
        assert_eq!((danger, stale), (Some(95), Some(300)));
        let hot = cached(97, now + 3600, now);
        assert!(defers(&hot, danger));
        assert!(!defers(&hot, Some(100)));
        let t0 = Instant::now();
        let mut backoff = ClaudeSyncBackoff::new(secs(120), secs(1800));
        backoff.record(
            ClaudeSyncOutcome::RateLimited {
                retry_after: Some(secs(1800)),
            },
            t0,
        );
        let unusable = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(secs(2))
            .connect_lazy("postgres://agentdesk:agentdesk@127.0.0.1:1/agentdesk")
            .expect("a lazy pool never dials on construction");
        // The real resolver must fail to None, not supply the YAML threshold.
        let (attempt, resolved_danger) =
            claude_tick_should_attempt(&mut backoff, t0 + secs(120), &unusable, now).await;
        assert_eq!(
            resolved_danger, None,
            "tick must use the persisted threshold"
        );
        assert!(
            attempt,
            "unreadable persisted config must release the polling hold"
        );
        // The staleness window comes back from the same parser but is not an
        // input: a row older than 300 s — or than the 600 s default — still has
        // to be re-observed, so it must not switch the base cadence off.
        assert!(defers(&cached(100, now + 3600, now - 900), Some(100)));
    }

    /// An unreadable runtime-config yields None, which polling treats as pressure.
    #[tokio::test]
    async fn unreadable_runtime_config_resolves_to_no_threshold() {
        let unusable = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(secs(2))
            .connect_lazy("postgres://agentdesk:agentdesk@127.0.0.1:1/agentdesk")
            .expect("a lazy pool never dials on construction");
        let resolved = policy::effective_danger_pct_pg(&unusable).await;
        assert_eq!(resolved, None);
        // And `None` is pressure, so the loop keeps the base cadence rather than failing open.
        assert!(snapshots::is_deferring_snapshot(
            Some(&cached(40, 1_000_000 + 3600, 1_000_000)),
            None,
            1_000_000,
        ));
    }

    #[test]
    fn parses_openai_relative_reset_duration() {
        assert_eq!(parse_rate_limit_duration_seconds("6m0s"), Some(360));
        assert_eq!(parse_rate_limit_duration_seconds("1s"), Some(1));
        assert_eq!(parse_rate_limit_reset_value("500ms", 1_000), Some(1_001));
    }

    #[test]
    fn parses_rfc3339_reset_timestamp() {
        assert_eq!(
            parse_rate_limit_reset_value("2026-06-17T00:00:00Z", 1_000),
            Some(1_781_654_400)
        );
    }

    #[test]
    fn maps_fable_weekly_scoped_limit_without_synthesizing_missing_sonnet() {
        let data = serde_json::json!({
            "five_hour": {"utilization": 5.0, "resets_at": "2026-07-24T00:00:00Z"},
            "seven_day": {"utilization": 58.0, "resets_at": "2026-07-28T00:00:00Z"},
            "seven_day_sonnet": null,
            "limits": [{
                "kind": "weekly_scoped",
                "percent": 55.0,
                "resets_at": "2026-07-28T00:00:00Z",
                "scope": {"model": {"display_name": "Fable"}}
            }]
        });

        let buckets = parse_claude_oauth_usage_buckets(&data);
        assert_eq!(buckets.len(), 3);
        assert_eq!(buckets[2]["name"], "7d Fable");
        assert_eq!(buckets[2]["used"], 55);
        assert_eq!(buckets[2]["limit"], 100);
        assert_eq!(buckets[2]["remaining"], 45);
        assert_eq!(buckets[2]["reset"], 1_785_196_800);
    }

    #[test]
    fn omits_fable_bucket_when_percent_is_missing_null_or_non_numeric() {
        for invalid_percent in [
            serde_json::Value::Null,
            serde_json::json!("55"),
            serde_json::json!({"renamed": 55.0}),
        ] {
            let mut fable = serde_json::json!({
                "kind": "weekly_scoped",
                "resets_at": "2026-07-28T00:00:00Z",
                "scope": {"model": {"display_name": "Fable"}}
            });
            if !invalid_percent.is_object() {
                fable["percent"] = invalid_percent;
            }
            let data = serde_json::json!({"limits": [fable]});

            assert!(
                parse_claude_oauth_usage_buckets(&data).is_empty(),
                "invalid Fable usage must not synthesize 0%: {data}"
            );
        }
    }

    #[test]
    fn selects_numeric_fable_from_multiple_scoped_limits() {
        let data = serde_json::json!({
            "limits": [
                {
                    "kind": "weekly_scoped",
                    "percent": 73.0,
                    "scope": {"model": {"display_name": "Sonnet"}}
                },
                {
                    "kind": "weekly_scoped",
                    "percent": null,
                    "scope": {"model": {"display_name": "Fable"}}
                },
                {
                    "kind": "weekly_scoped",
                    "percent": 41.5,
                    "scope": {"model": {"display_name": "Fable"}}
                }
            ]
        });

        let buckets = parse_claude_oauth_usage_buckets(&data);
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0]["name"], "7d Fable");
        assert_eq!(buckets[0]["utilization"], 41.5);
        assert_eq!(buckets[0]["used"], 41);
    }
}
