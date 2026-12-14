use super::auth_profiles;
use super::quota_sources::{Observation, SelectedSource, choose};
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
            _ if bucket.get("utilization").and_then(Value::as_f64).is_some() => bucket
                .get("utilization")
                .and_then(Value::as_f64)
                .map(|value| value.floor().clamp(0.0, 100.0) as u64),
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
        },
    ))
}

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

#[derive(Debug, Clone)]
pub(super) struct PressureCandidates {
    pub(super) direct: Option<Observation<ProviderPressureSnapshot>>,
    pub(super) tracker: Option<Observation<ProviderPressureSnapshot>>,
}

impl PressureCandidates {
    pub(super) fn direct(value: ProviderPressureSnapshot) -> Self {
        let direct = Observation {
            captured_ms: value.fetched_at.saturating_mul(1_000),
            available: !value.malformed && !value.unsupported,
            value,
        };
        Self {
            direct: Some(direct),
            tracker: None,
        }
    }
}

pub(super) fn evaluate_account_pressure(
    provider: &str,
    candidates: Option<&PressureCandidates>,
    danger_pct: u64,
    stale_sec: i64,
    now: i64,
) -> ProviderPressureDecision {
    let Some(candidates) = candidates else {
        return evaluate_provider_pressure(provider, None, danger_pct, stale_sec, now);
    };
    let now_ms = now.saturating_mul(1_000);
    let direct = candidates.direct.as_ref();
    let tracker = candidates.tracker.as_ref();
    match choose(direct, tracker, now_ms, stale_sec) {
        Some((SelectedSource::Tracker, false)) => evaluate_provider_pressure(
            provider,
            tracker.map(|entry| &entry.value),
            danger_pct,
            i64::MAX,
            now,
        ),
        Some((SelectedSource::Direct, _)) => evaluate_provider_pressure(
            provider,
            direct.map(|entry| &entry.value),
            danger_pct,
            stale_sec,
            now,
        ),
        Some((SelectedSource::Tracker, true)) => {
            let mut decision = ProviderPressureDecision::allow(
                PressureReasonCode::StaleTelemetry,
                Some(provider.to_string()),
                danger_pct,
            );
            decision.cache_age_sec = tracker.map(|entry| now.saturating_sub(entry.fetched_at()));
            decision
        }
        None => evaluate_provider_pressure(provider, None, danger_pct, stale_sec, now),
    }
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

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn matching_tracker_expires_without_refresh_and_never_rounds_into_pressure() {
        let snapshot = |pct: f64, fetched_at, available| {
            let (_, value) = snapshot_from_provider_payload(&serde_json::json!({
                "provider": "claude", "fetched_at": fetched_at,
                "buckets": [{"utilization": pct, "reset": 12_000}],
            }))
            .unwrap();
            Observation {
                value,
                captured_ms: fetched_at * 1_000,
                available,
            }
        };
        let direct = snapshot(25.0, 6_700, true);
        let mut a = PressureCandidates {
            direct: Some(direct.clone()),
            tracker: Some(snapshot(100.0, 5_000, true)),
        };
        let b = PressureCandidates::direct(direct.value);
        let evaluate =
            |candidates, now| evaluate_account_pressure("claude", Some(candidates), 100, 600, now);
        assert!(evaluate(&a, 6_800).verdict.is_defer());
        assert!(!evaluate(&b, 6_800).verdict.is_defer());
        assert_eq!(evaluate(&a, 6_801).utilization_pct, Some(25));
        assert_eq!(
            evaluate(&a, 7_302).reason_code,
            PressureReasonCode::StaleTelemetry
        );
        a.tracker = Some(snapshot(99.5, 5_000, true));
        assert_eq!(evaluate(&a, 6_800).utilization_pct, Some(99));
        assert!(!evaluate(&a, 6_800).verdict.is_defer());
        a.tracker = Some(snapshot(100.0, 5_000, false));
        assert_eq!(evaluate(&a, 6_800).utilization_pct, Some(25));
        a.tracker = Some(snapshot(100.0, 7_000, true));
        assert_eq!(evaluate(&a, 6_800).utilization_pct, Some(25));
    }
}
