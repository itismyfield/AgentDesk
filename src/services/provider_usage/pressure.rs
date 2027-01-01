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

#[derive(Debug, Clone)]
struct PressureBucket {
    name: String,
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
            name: bucket["name"].as_str().unwrap_or_default().to_owned(),
            utilization_pct,
            reset_at: count("reset").filter(|reset| *reset > 0),
        })
    }

    fn elapsed(&self, now: i64) -> bool {
        self.reset_at.is_some_and(|reset| reset <= now)
    }

    fn at_work_line(&self, pct: u64, free_sec: i64, now: i64) -> bool {
        let frees_soon = |reset: i64| reset.saturating_sub(now) <= free_sec;
        self.name == "7d" && self.utilization_pct >= pct && !self.reset_at.is_some_and(frees_soon)
    }
}

pub fn weekly_lead(used_pct: f64, reset_at: i64, now: i64) -> Option<f64> {
    const WEEK_SEC: f64 = 604_800.0;
    let left = reset_at.saturating_sub(now);
    (left > 0).then(|| 100.0 - left as f64 * 100.0 / WEEK_SEC - used_pct)
}

impl ProviderPressureSnapshot {
    fn current(&self, stale_sec: i64, now: i64) -> Option<&Self> {
        if let Some(deadline) = self.external_deadline_millis {
            if !self.available
                || now.saturating_mul(1000) >= deadline
                || self.fetched_at.saturating_sub(now) > 30
                || self.buckets.iter().all(|bucket| bucket.elapsed(now))
            {
                return self.direct_fallback.as_ref()?.current(stale_sec, now);
            }
        } else if now.saturating_sub(self.fetched_at) > stale_sec {
            return None;
        }
        Some(self)
    }

    pub fn defers(&self, danger_pct: u64, stale_sec: i64, now: i64) -> bool {
        self.reset(danger_pct, stale_sec, now).is_some()
    }

    pub(super) fn utilization(&self, stale: i64, now: i64) -> Option<u64> {
        let current = self.current(stale, now)?;
        current
            .buckets
            .iter()
            .filter(|bucket| current.available && !bucket.elapsed(now))
            .map(|bucket| bucket.utilization_pct)
            .max()
    }

    pub(super) fn weekly_lead(&self, stale: i64, now: i64) -> Option<f64> {
        let current = self.current(stale, now).filter(|quota| quota.available)?;
        let week = current.buckets.iter().find(|bucket| bucket.name == "7d")?;
        weekly_lead(week.utilization_pct as f64, week.reset_at?, now)
    }

    pub(super) fn reset(&self, danger: u64, stale: i64, now: i64) -> Option<i64> {
        let full = |b: &&PressureBucket| b.utilization_pct >= danger && !b.elapsed(now);
        let buckets = self.current(stale, now)?.buckets.iter().filter(full);
        buckets.map(|b| b.reset_at.unwrap_or(now + 60)).max()
    }

    pub fn at_work_line(&self, pct: u64, free_sec: i64, stale_sec: i64, now: i64) -> bool {
        self.work_reset(pct, free_sec, stale_sec, now).is_some()
    }

    pub(super) fn work_reset(&self, pct: u64, free_sec: i64, stale: i64, now: i64) -> Option<i64> {
        self.current(stale, now)?
            .buckets
            .iter()
            .filter(|b| b.at_work_line(pct, free_sec, now))
            .map(|b| {
                b.reset_at
                    .map_or(now + 60, |at| at.saturating_sub(free_sec))
            })
            .max()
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
