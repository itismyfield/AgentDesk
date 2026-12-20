use super::auth_profiles;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureReasonCode {
    GateDisabled,
    BelowDanger,
    DangerThreshold,
    NoTelemetry,
    StaleTelemetry,
    MalformedTelemetry,
    UnsupportedProvider,
    UnknownUtilization,
    ProviderUnresolved,
}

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

#[derive(Debug, Clone, Serialize)]
pub struct ProviderPressureDecision {
    pub verdict: PressureVerdict,
    pub reason_code: PressureReasonCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utilization_pct: Option<u64>,
    pub danger_pct: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_age_sec: Option<i64>,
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

#[derive(Debug, Clone)]
pub struct PressureBucketSnapshot {
    pub utilization_pct: u64,
    pub reset_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ProviderPressureSnapshot {
    pub max_utilization_pct: Option<u64>,
    pub busy_reset_at: Option<i64>,
    pub pressure_buckets: Vec<PressureBucketSnapshot>,
    pub fetched_at: i64,
    pub unsupported: bool,
    pub malformed: bool,
    pub(super) available: bool,
    pub(super) external_deadline_millis: Option<i64>,
    pub(super) direct_fallback: Option<Box<Self>>,
}

pub fn snapshot_from_provider_payload(
    payload: &Value,
) -> Option<(String, ProviderPressureSnapshot)> {
    let provider = payload
        .get("provider")
        .and_then(Value::as_str)?
        .to_lowercase();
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
                available: true,
                external_deadline_millis: None,
                direct_fallback: None,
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
                available: true,
                external_deadline_millis: None,
                direct_fallback: None,
            },
        ));
    };

    let external_codex = provider == "codex" && payload["source"] == "external";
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
            _ if !external_codex && bucket.get("utilization").and_then(Value::as_f64).is_some() => {
                bucket
                    .get("utilization")
                    .and_then(Value::as_f64)
                    .map(|value| value.floor().clamp(0.0, 100.0) as u64)
            }
            (Some(100), Some(used)) => {
                if used >= 100 && remaining.is_some_and(|value| value > 0) {
                    Some(99)
                } else {
                    Some(used.clamp(0, 100) as u64)
                }
            }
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
            malformed: !had_util_bucket,
            available: payload["available"].as_bool().unwrap_or(true),
            external_deadline_millis: (payload["source"] == "external")
                .then(|| {
                    let captured = payload["captured_at_millis"].as_i64()?;
                    let stale = payload["stale_sec"].as_i64()?;
                    captured.checked_add(stale.checked_mul(1000)?)
                })
                .flatten(),
            direct_fallback: None,
        },
    ))
}

pub fn pressure_snapshot_from_payloads(
    payloads: &[Value],
) -> HashMap<String, ProviderPressureSnapshot> {
    let mut map = HashMap::<String, ProviderPressureSnapshot>::new();
    for payload in payloads {
        if let Some((provider, mut snapshot)) = snapshot_from_provider_payload(payload) {
            let profile_id = payload
                .get("profile_id")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let key = auth_profiles::account_key(&provider, profile_id);
            if snapshot.external_deadline_millis.is_some() {
                snapshot.direct_fallback = map.remove(&key).map(Box::new);
            } else if let Some(external) = map
                .get_mut(&key)
                .filter(|current| current.external_deadline_millis.is_some())
            {
                external.direct_fallback = Some(Box::new(snapshot));
                continue;
            }
            map.insert(key, snapshot);
        }
    }
    map
}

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

    let (snapshot, expired_external) = match snapshot.external_deadline_millis {
        Some(deadline)
            if !snapshot.available
                || now.saturating_mul(1000) >= deadline
                || snapshot.fetched_at.saturating_sub(now) > 30
                || snapshot
                    .pressure_buckets
                    .iter()
                    .all(|bucket| bucket.reset_at.is_some_and(|reset| reset <= now)) =>
        {
            (
                snapshot.direct_fallback.as_deref().unwrap_or(snapshot),
                snapshot.direct_fallback.is_none(),
            )
        }
        _ => (snapshot, false),
    };

    if snapshot.unsupported {
        return ProviderPressureDecision::allow(
            PressureReasonCode::UnsupportedProvider,
            provider_owned,
            danger_pct,
        );
    }

    let cache_age = now.saturating_sub(snapshot.fetched_at);
    if expired_external || (snapshot.external_deadline_millis.is_none() && cache_age > stale_sec) {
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
