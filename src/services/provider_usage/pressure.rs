use super::auth_profiles;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;

/// Stable reason codes for a gate decision. Serialized as snake_case strings in
/// the additive `/dispatch-next` and `/api/health/detail` payloads. Additive
/// only: never remove or retype an existing variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureReasonCode {
    /// Gate is disabled by runtime config; always allow.
    GateDisabled,
    /// Fresh telemetry shows utilization below the danger threshold.
    BelowDanger,
    /// Fresh telemetry shows utilization at or above the danger threshold.
    DangerThreshold,
    /// No cache row for the provider; allow (fail-open).
    NoTelemetry,
    /// Cache row is older than the stale window; allow (fail-open).
    StaleTelemetry,
    /// Cache row is malformed / unparseable; allow (fail-open).
    MalformedTelemetry,
    /// Provider has no rate-limit telemetry source; allow.
    UnsupportedProvider,
    /// Provider utilization is structurally unknown (e.g. Gemini); allow.
    UnknownUtilization,
    /// Could not resolve a provider for the agent; allow (fail-open).
    ProviderUnresolved,
}

/// Coarse classification of a decision. `allow` -> dispatch may proceed;
/// `defer` -> dispatch is held (entry stays pending).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureVerdict {
    Allow,
    Defer,
}

impl PressureVerdict {
    pub fn is_defer(self) -> bool {
        matches!(self, PressureVerdict::Defer)
    }
}

/// Serializable decision returned by the evaluator. Stable contract consumed by
/// the auto-queue activation loop and the additive API payloads.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderPressureDecision {
    pub verdict: PressureVerdict,
    pub reason_code: PressureReasonCode,
    /// Resolved provider, when known (None when unresolved).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Observed utilization percent that drove a `defer`, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utilization_pct: Option<u64>,
    /// Danger threshold that was applied.
    pub danger_pct: u64,
    /// Age of the telemetry row in seconds at evaluation time, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_age_sec: Option<i64>,
    /// Best-effort reset timestamp hint (unix seconds) for the busy bucket.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_reset_at: Option<i64>,
}

impl ProviderPressureDecision {
    pub(super) fn allow(
        reason_code: PressureReasonCode,
        provider: Option<String>,
        danger_pct: u64,
    ) -> Self {
        Self {
            verdict: PressureVerdict::Allow,
            reason_code,
            provider,
            utilization_pct: None,
            danger_pct,
            cache_age_sec: None,
            estimated_reset_at: None,
        }
    }
}

/// Snapshot of one provider's pressure, derived from a `rate_limit_cache` row.
/// Stored in-memory so the dispatch path never touches Postgres.
#[derive(Debug, Clone)]
pub struct PressureBucketSnapshot {
    pub utilization_pct: u64,
    pub reset_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ProviderPressureSnapshot {
    /// Highest utilization percent across the provider's buckets, when known.
    pub max_utilization_pct: Option<u64>,
    /// Latest reset timestamp (unix seconds) among the bucket(s) with the
    /// highest utilization, when known.
    pub busy_reset_at: Option<i64>,
    /// Per-bucket utilization/reset facts used by the evaluator. Keeping this
    /// lets a runtime danger-threshold change evaluate every dangerous bucket
    /// rather than only the single max-utilization bucket cached at sync time.
    pub pressure_buckets: Vec<PressureBucketSnapshot>,
    /// Unix-seconds timestamp the underlying cache row was fetched.
    pub fetched_at: i64,
    /// Provider has no telemetry source — always allow.
    pub unsupported: bool,
    /// Row existed but no parseable utilization could be derived (e.g. Gemini
    /// quota-only buckets) — degrade to UnknownAllow.
    pub malformed: bool,
}

/// Build a [`ProviderPressureSnapshot`] from a single provider's cache-payload
/// JSON `Value` (the same `{provider, buckets, fetched_at, stale, unsupported}`
/// shape produced by `build_rate_limit_provider_payloads_pg`). Pure helper so it
/// is unit-testable without a database.
pub fn snapshot_from_provider_payload(
    payload: &Value,
) -> Option<(String, ProviderPressureSnapshot)> {
    let provider = payload
        .get("provider")
        .and_then(Value::as_str)?
        .to_lowercase();
    // Antigravity usage is display-only.
    if provider == crate::domain::provider::ProviderKind::Antigravity.as_str() {
        return None;
    }
    let fetched_at = payload
        .get("fetched_at")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let unsupported = payload
        .get("unsupported")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if unsupported {
        return Some((
            provider,
            ProviderPressureSnapshot {
                max_utilization_pct: None,
                busy_reset_at: None,
                pressure_buckets: Vec::new(),
                fetched_at,
                unsupported: true,
                malformed: false,
            },
        ));
    }

    let buckets = payload.get("buckets").and_then(Value::as_array);
    let Some(buckets) = buckets else {
        return Some((
            provider,
            ProviderPressureSnapshot {
                max_utilization_pct: None,
                busy_reset_at: None,
                pressure_buckets: Vec::new(),
                fetched_at,
                unsupported: false,
                malformed: true,
            },
        ));
    };

    // Derive utilization% from each bucket. Buckets are
    // `{name, limit, used, remaining, reset}`. Claude/Codex encode utilization
    // as `used` with `limit == 100`. Gemini encodes quota-only buckets with
    // `used == 0` and a non-100 `limit`, which is NOT a real utilization signal,
    // so those are treated as unknown (malformed) and fail open.
    let mut max_util: Option<u64> = None;
    let mut busy_reset: Option<i64> = None;
    let mut pressure_buckets = Vec::new();
    let mut had_util_bucket = false;
    for bucket in buckets {
        let limit = bucket.get("limit").and_then(Value::as_i64);
        let used = bucket.get("used").and_then(Value::as_i64);
        let remaining = bucket.get("remaining").and_then(Value::as_i64);
        let reset = bucket
            .get("reset")
            .and_then(Value::as_i64)
            .filter(|reset| *reset > 0);
        let util = match (limit, used) {
            // Prefer precise utilization when cache writers provide it. Floor
            // fractional values so 99.5% is still below the default 100% gate;
            // exhaustion is represented by 100% or remaining==0.
            _ if bucket.get("utilization").and_then(Value::as_f64).is_some() => bucket
                .get("utilization")
                .and_then(Value::as_f64)
                .map(|value| value.floor().clamp(0.0, 100.0) as u64),
            // Percent-encoded bucket (Claude/Codex): limit == 100, used is %.
            (Some(100), Some(used)) => {
                if used >= 100 && remaining.is_some_and(|value| value > 0) {
                    Some(99)
                } else {
                    Some(used.clamp(0, 100) as u64)
                }
            }
            // Generic ratio bucket: derive percent from used/limit.
            (Some(limit), Some(used)) if limit > 0 && used > 0 => {
                let percent = ((used as f64 / limit as f64) * 100.0)
                    .floor()
                    .clamp(0.0, 100.0) as u64;
                Some(if remaining.is_some_and(|value| value == 0) {
                    100
                } else {
                    percent
                })
            }
            _ => None,
        };
        if let Some(util) = util {
            had_util_bucket = true;
            pressure_buckets.push(PressureBucketSnapshot {
                utilization_pct: util,
                reset_at: reset,
            });
            if max_util.is_none_or(|current| util > current) {
                max_util = Some(util);
                busy_reset = reset;
            } else if max_util == Some(util) {
                busy_reset = match (busy_reset, reset) {
                    (Some(current), Some(candidate)) => Some(current.max(candidate)),
                    (None, Some(candidate)) => Some(candidate),
                    (current, None) => current,
                };
            }
        }
    }

    Some((
        provider,
        ProviderPressureSnapshot {
            max_utilization_pct: max_util,
            busy_reset_at: busy_reset,
            pressure_buckets,
            fetched_at,
            unsupported: false,
            // No bucket carried a usable utilization signal -> unknown.
            malformed: !had_util_bucket,
        },
    ))
}

/// Convert a list of provider payloads (from
/// `build_rate_limit_provider_payloads_pg`) into the in-memory pressure map.
pub fn pressure_snapshot_from_payloads(
    payloads: &[Value],
) -> HashMap<String, ProviderPressureSnapshot> {
    let mut map = HashMap::new();
    for payload in payloads {
        if let Some((provider, snapshot)) = snapshot_from_provider_payload(payload) {
            let profile_id = payload
                .get("profile_id")
                .and_then(Value::as_str)
                .unwrap_or("default");
            map.insert(auth_profiles::account_key(&provider, profile_id), snapshot);
        }
    }
    map
}

/// Pure evaluator: given a (possibly absent) provider pressure snapshot and the
/// effective thresholds, decide whether to allow or defer. No I/O, no globals —
/// fully unit-testable. `now` is unix seconds.
pub fn evaluate_provider_pressure(
    provider: &str,
    snapshot: Option<&ProviderPressureSnapshot>,
    danger_pct: u64,
    stale_sec: i64,
    now: i64,
) -> ProviderPressureDecision {
    let provider_owned = Some(provider.to_string());
    let Some(snapshot) = snapshot else {
        return ProviderPressureDecision::allow(
            PressureReasonCode::NoTelemetry,
            provider_owned,
            danger_pct,
        );
    };

    if snapshot.unsupported {
        return ProviderPressureDecision::allow(
            PressureReasonCode::UnsupportedProvider,
            provider_owned,
            danger_pct,
        );
    }

    let cache_age = now.saturating_sub(snapshot.fetched_at);
    if cache_age > stale_sec {
        let mut decision = ProviderPressureDecision::allow(
            PressureReasonCode::StaleTelemetry,
            provider_owned,
            danger_pct,
        );
        decision.cache_age_sec = Some(cache_age);
        return decision;
    }

    if snapshot.malformed {
        return ProviderPressureDecision::allow(
            PressureReasonCode::MalformedTelemetry,
            provider_owned,
            danger_pct,
        );
    }

    let Some(util) = snapshot.max_utilization_pct else {
        return ProviderPressureDecision::allow(
            PressureReasonCode::UnknownUtilization,
            provider_owned,
            danger_pct,
        );
    };

    let fallback_bucket;
    let pressure_buckets = if snapshot.pressure_buckets.is_empty() {
        fallback_bucket = [PressureBucketSnapshot {
            utilization_pct: util,
            reset_at: snapshot.busy_reset_at,
        }];
        fallback_bucket.as_slice()
    } else {
        snapshot.pressure_buckets.as_slice()
    };

    let dangerous_buckets = pressure_buckets
        .iter()
        .filter(|bucket| bucket.utilization_pct >= danger_pct)
        .collect::<Vec<_>>();

    if !dangerous_buckets.is_empty() {
        let dangerous_util = dangerous_buckets
            .iter()
            .map(|bucket| bucket.utilization_pct)
            .max()
            .unwrap_or(util);
        let latest_reset = dangerous_buckets
            .iter()
            .filter_map(|bucket| bucket.reset_at)
            .max();
        let latest_future_reset = dangerous_buckets
            .iter()
            .filter_map(|bucket| bucket.reset_at.filter(|reset_at| *reset_at > now))
            .max();

        // Every dangerous bucket has an expired reset timestamp: the pressure
        // windows the cached utilization describes have expired. If any
        // dangerous bucket has no reset, keep deferring because expiration cannot
        // be proven.
        if dangerous_buckets
            .iter()
            .all(|bucket| bucket.reset_at.is_some_and(|reset_at| reset_at <= now))
        {
            let mut decision = ProviderPressureDecision::allow(
                PressureReasonCode::StaleTelemetry,
                provider_owned,
                danger_pct,
            );
            decision.utilization_pct = Some(dangerous_util);
            decision.cache_age_sec = Some(cache_age);
            decision.estimated_reset_at = latest_reset;
            return decision;
        }
        ProviderPressureDecision {
            verdict: PressureVerdict::Defer,
            reason_code: PressureReasonCode::DangerThreshold,
            provider: provider_owned,
            utilization_pct: Some(dangerous_util),
            danger_pct,
            cache_age_sec: Some(cache_age),
            estimated_reset_at: latest_future_reset.or(latest_reset),
        }
    } else {
        let mut decision = ProviderPressureDecision::allow(
            PressureReasonCode::BelowDanger,
            provider_owned,
            danger_pct,
        );
        decision.utilization_pct = Some(util);
        decision.cache_age_sec = Some(cache_age);
        decision
    }
}
