use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct ProviderPressureSnapshot {
    buckets: Vec<PressureBucket>,
    pub fetched_at: i64,
    available: bool,
    external_deadline_millis: Option<i64>,
    direct_fallback: Option<Box<Self>>,
}

#[derive(Debug, Clone, Copy)]
struct PressureBucket {
    utilization_pct: u64,
    reset_at: Option<i64>,
}

impl PressureBucket {
    fn parse(bucket: &Value, external_codex: bool) -> Option<Self> {
        let count = |key: &str| bucket[key].as_i64();
        let remaining = count("remaining");
        let measured = bucket["utilization"].as_f64().filter(|_| !external_codex);
        let utilization_pct = match (measured, count("limit"), count("used")) {
            (Some(value), _, _) => value.floor().clamp(0.0, 100.0) as u64,
            (_, Some(100), Some(used)) if used >= 100 && remaining.is_some_and(|left| left > 0) => {
                99
            }
            (_, Some(100), Some(used)) => used.clamp(0, 100) as u64,
            (_, Some(limit), Some(used)) if limit > 0 && used > 0 => {
                if remaining == Some(0) {
                    100
                } else {
                    (used as f64 / limit as f64 * 100.0)
                        .floor()
                        .clamp(0.0, 100.0) as u64
                }
            }
            _ => return None,
        };
        Some(Self {
            utilization_pct,
            reset_at: count("reset").filter(|reset| *reset > 0),
        })
    }

    fn elapsed(&self, now: i64) -> bool {
        self.reset_at.is_some_and(|reset| reset <= now)
    }
}

impl ProviderPressureSnapshot {
    pub fn defers(&self, danger_pct: u64, stale_sec: i64, now: i64) -> bool {
        if let Some(deadline) = self.external_deadline_millis {
            if !self.available
                || now.saturating_mul(1000) >= deadline
                || self.fetched_at.saturating_sub(now) > 30
                || self.buckets.iter().all(|bucket| bucket.elapsed(now))
            {
                return self
                    .direct_fallback
                    .as_ref()
                    .is_some_and(|direct| direct.defers(danger_pct, stale_sec, now));
            }
        } else if now.saturating_sub(self.fetched_at) > stale_sec {
            return false;
        }
        self.buckets
            .iter()
            .any(|bucket| bucket.utilization_pct >= danger_pct && !bucket.elapsed(now))
    }
}

pub fn snapshot_from_provider_payload(
    payload: &Value,
) -> Option<(String, ProviderPressureSnapshot)> {
    let provider = payload["provider"].as_str()?.to_lowercase();
    if provider == crate::domain::provider::ProviderKind::Antigravity.as_str() {
        return None;
    }
    let external = payload["source"] == "external";
    let buckets = payload["buckets"]
        .as_array()
        .filter(|_| payload["unsupported"] != true)
        .into_iter()
        .flatten()
        .filter_map(|bucket| PressureBucket::parse(bucket, external && provider == "codex"))
        .collect();
    let external_deadline_millis = payload["captured_at_millis"]
        .as_i64()
        .zip(payload["stale_sec"].as_i64())
        .filter(|_| external)
        .and_then(|(captured, stale)| captured.checked_add(stale.checked_mul(1000)?));
    Some((
        provider,
        ProviderPressureSnapshot {
            buckets,
            fetched_at: payload["fetched_at"].as_i64().unwrap_or(0),
            available: payload["available"].as_bool().unwrap_or(true),
            external_deadline_millis,
            direct_fallback: None,
        },
    ))
}

pub fn pressure_snapshot_from_payloads(
    payloads: &[Value],
) -> HashMap<String, ProviderPressureSnapshot> {
    let mut map = HashMap::<String, ProviderPressureSnapshot>::new();
    for payload in payloads {
        let Some((provider, mut snapshot)) = snapshot_from_provider_payload(payload) else {
            continue;
        };
        let key = account_key(
            &provider,
            payload["profile_id"].as_str().unwrap_or("default"),
        );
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
    map
}

pub(super) fn account_key(provider: &str, profile_id: &str) -> String {
    if profile_id.is_empty() || profile_id == "default" {
        provider.to_string()
    } else {
        format!("{provider}:{profile_id}")
    }
}
