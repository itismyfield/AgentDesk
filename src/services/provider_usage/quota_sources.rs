use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, types::Json};
use uuid::Uuid;

const TRACKER_MAX_AGE_MS: i64 = 1_800_000;
const TRACKER_NAMESPACE: &str = "ai_limits_tracker";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectSource {
    DirectSubscription,
    DirectApi,
}

impl DirectSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectSubscription => "direct_subscription",
            Self::DirectApi => "direct_api",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "direct_subscription" => Some(Self::DirectSubscription),
            "direct_api" => Some(Self::DirectApi),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackerProvider {
    Claude,
    Codex,
}

impl TrackerProvider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackerWindow {
    FiveHours,
    Weekly,
    WeeklyOpus,
}

impl TrackerWindow {
    fn label(self) -> &'static str {
        match self {
            Self::FiveHours => "5h",
            Self::Weekly => "7d",
            Self::WeeklyOpus => "7d Opus",
        }
    }

    pub(super) fn affects_pressure(self) -> bool {
        !matches!(self, Self::WeeklyOpus)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackerBucket {
    pub window: TrackerWindow,
    pub utilization: Option<f64>,
    pub resets_at_ms: Option<i64>,
}

impl TrackerBucket {
    pub fn from_remaining(
        window: TrackerWindow,
        remaining_pct: Option<f64>,
        resets_at_ms: Option<i64>,
    ) -> Option<Self> {
        if remaining_pct.is_some_and(|pct| !(0.0..=100.0).contains(&pct))
            || resets_at_ms.is_some_and(|at| at <= 0)
        {
            return None;
        }
        Some(Self {
            window,
            utilization: remaining_pct.map(|pct| 100.0 - pct),
            resets_at_ms,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackerSample {
    pub provider: TrackerProvider,
    pub account_number: u16,
    pub buckets: Vec<TrackerBucket>,
}

impl TrackerSample {
    fn is_valid(&self) -> bool {
        (1..=9999).contains(&self.account_number)
            && (1..=3).contains(&self.buckets.len())
            && self.buckets.iter().enumerate().all(|(index, bucket)| {
                bucket
                    .utilization
                    .is_none_or(|pct| (0.0..=100.0).contains(&pct))
                    && bucket.resets_at_ms.is_none_or(|at| at > 0)
                    && (self.provider == TrackerProvider::Claude
                        || bucket.window != TrackerWindow::WeeklyOpus)
                    && !self.buckets[..index]
                        .iter()
                        .any(|prior| prior.window == bucket.window)
            })
    }

    pub fn dashboard_buckets(&self, pressure_only: bool, corroborates_fable: bool) -> Vec<Value> {
        self.buckets
            .iter()
            .filter(|bucket| {
                !pressure_only || bucket.window.affects_pressure() || corroborates_fable
            })
            .map(|bucket| {
                let name = if corroborates_fable && bucket.window == TrackerWindow::WeeklyOpus {
                    "7d Fable"
                } else {
                    bucket.window.label()
                };
                json!({
                    "name": name,
                    "limit": 100,
                    "used": bucket.utilization,
                    "remaining": bucket.utilization.map(|pct| 100.0 - pct),
                    "reset": bucket.resets_at_ms.map(|at| at / 1_000),
                    "utilization": bucket.utilization,
                })
            })
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct Observation<T> {
    pub value: T,
    pub captured_ms: i64,
    pub available: bool,
}

impl<T> Observation<T> {
    fn age_at(&self, now_ms: i64) -> Option<i64> {
        (self.captured_ms > 0 && self.captured_ms <= now_ms).then(|| now_ms - self.captured_ms)
    }

    fn fresh_at(&self, now_ms: i64, ttl_ms: i64) -> bool {
        self.available && self.age_at(now_ms).is_some_and(|age| age <= ttl_ms)
    }

    pub fn fetched_at(&self) -> i64 {
        self.captured_ms / 1_000
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedSource {
    Tracker,
    Direct,
}

pub fn choose<Direct, Tracker>(
    direct: Option<&Observation<Direct>>,
    tracker: Option<&Observation<Tracker>>,
    now_ms: i64,
    direct_max_age_secs: i64,
) -> Option<(SelectedSource, bool)> {
    if tracker.is_some_and(|row| row.fresh_at(now_ms, TRACKER_MAX_AGE_MS)) {
        return Some((SelectedSource::Tracker, false));
    }
    if direct.is_some_and(|row| row.fresh_at(now_ms, direct_max_age_secs.saturating_mul(1_000))) {
        return Some((SelectedSource::Direct, false));
    }
    let direct_at = direct
        .filter(|row| row.age_at(now_ms).is_some())
        .map(|row| row.captured_ms);
    let tracker_at = tracker
        .filter(|row| row.age_at(now_ms).is_some())
        .map(|row| row.captured_ms);
    match (direct_at, tracker_at) {
        (None, None) => None,
        (None, Some(_)) => Some((SelectedSource::Tracker, true)),
        (Some(direct_at), Some(tracker_at)) if tracker_at >= direct_at => {
            Some((SelectedSource::Tracker, true))
        }
        (Some(_), _) => Some((SelectedSource::Direct, true)),
    }
}

pub fn direct_has_measurement(data: &Value) -> bool {
    if data.get("unsupported").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    data.get("buckets")
        .and_then(Value::as_array)
        .is_some_and(|buckets| {
            buckets.iter().any(|bucket| {
                bucket
                    .get("utilization")
                    .and_then(Value::as_f64)
                    .is_some_and(|pct| pct >= 0.0)
                    || (bucket
                        .get("limit")
                        .and_then(Value::as_f64)
                        .is_some_and(|limit| limit > 0.0)
                        && bucket
                            .get("used")
                            .and_then(Value::as_f64)
                            .is_some_and(|used| used >= 0.0))
            })
        })
}

pub struct DirectQuota {
    pub data: Value,
    pub source: Option<DirectSource>,
}

pub struct ProfileQuota {
    pub provider: String,
    pub profile_id: String,
    pub direct: Option<Observation<DirectQuota>>,
    pub tracker: Option<Observation<TrackerSample>>,
}

impl ProfileQuota {
    pub fn corroborates_fable(&self) -> bool {
        let Some((tracker, direct)) = self.tracker.as_ref().zip(self.direct.as_ref()) else {
            return false;
        };
        if tracker.value.provider != TrackerProvider::Claude
            || direct.value.source != Some(DirectSource::DirectSubscription)
            || tracker.captured_ms != direct.captured_ms
        {
            return false;
        }
        let Some((percent, reset_ms)) = tracker
            .value
            .buckets
            .iter()
            .find(|bucket| bucket.window == TrackerWindow::WeeklyOpus)
            .and_then(|bucket| bucket.utilization.zip(bucket.resets_at_ms))
        else {
            return false;
        };
        direct
            .value
            .data
            .get("buckets")
            .and_then(Value::as_array)
            .is_some_and(|buckets| {
                let mut fable = buckets
                    .iter()
                    .filter(|bucket| bucket["name"].as_str() == Some("7d Fable"));
                fable.next().is_some_and(|bucket| {
                    bucket["utilization"]
                        .as_f64()
                        .is_some_and(|candidate| (candidate - percent).abs() < f64::EPSILON)
                        && bucket["reset"]
                            .as_i64()
                            .and_then(|reset| reset.checked_mul(1_000))
                            == Some(reset_ms)
                }) && fable.next().is_none()
            })
    }
}

pub struct QuotaRows {
    pub profiles: Vec<ProfileQuota>,
    pub display_only: Vec<Observation<TrackerSample>>,
}

#[derive(sqlx::FromRow)]
struct StoredQuota {
    provider: String,
    profile_id: String,
    data: Option<String>,
    fetched_at: Option<i64>,
    direct_source: Option<String>,
    quota_binding_version: i64,
    quota_binding_verified: bool,
    direct_binding_version: i64,
    tracker_binding_version: Option<i64>,
    tracker_captured_ms: Option<i64>,
    tracker_available: bool,
    tracker_sample: Option<Json<Value>>,
}

pub async fn read_quota_rows(pool: &PgPool) -> Result<QuotaRows, sqlx::Error> {
    let rows = sqlx::query_as::<_, StoredQuota>(
        "SELECT provider, profile_id, data, fetched_at, direct_source, quota_binding_version,
                quota_binding_verified, direct_binding_version, tracker_binding_version,
                tracker_captured_ms, tracker_available, tracker_sample
         FROM rate_limit_cache ORDER BY provider, profile_id",
    )
    .fetch_all(pool)
    .await?;
    let mut result = QuotaRows {
        profiles: Vec::new(),
        display_only: Vec::new(),
    };
    for row in rows {
        let display_only = row.provider == TRACKER_NAMESPACE;
        let tracker = row
            .tracker_sample
            .and_then(|sample| serde_json::from_value::<TrackerSample>(sample.0).ok())
            .zip(row.tracker_captured_ms)
            .filter(|(sample, _)| {
                row.tracker_binding_version == Some(row.quota_binding_version)
                    && row.quota_binding_version > 0
                    && sample.is_valid()
                    && if display_only {
                        row.profile_id == display_key(sample.provider, sample.account_number)
                    } else {
                        row.quota_binding_verified && row.provider == sample.provider.as_str()
                    }
            })
            .map(|(sample, captured_ms)| Observation {
                available: row.tracker_available
                    && (display_only
                        || sample
                            .buckets
                            .iter()
                            .any(|bucket| bucket.utilization.is_some())),
                value: sample,
                captured_ms,
            });
        if display_only {
            result.display_only.extend(tracker);
            continue;
        }
        if crate::domain::provider::retired_provider_id(&row.provider).is_some() {
            continue;
        }
        let source = row.direct_source.as_deref().and_then(DirectSource::parse);
        let direct = row
            .data
            .zip(row.fetched_at)
            .filter(|_| row.direct_binding_version == row.quota_binding_version)
            .filter(|_| {
                !row.quota_binding_verified || source == Some(DirectSource::DirectSubscription)
            })
            .and_then(|(data, at)| {
                let value: Value = serde_json::from_str(&data).ok()?;
                Some(Observation {
                    available: direct_has_measurement(&value),
                    value: DirectQuota {
                        data: value,
                        source,
                    },
                    captured_ms: at.checked_mul(1_000)?,
                })
            });
        result.profiles.push(ProfileQuota {
            provider: row.provider,
            profile_id: row.profile_id,
            direct,
            tracker,
        });
    }
    result
        .display_only
        .sort_by_key(|row| (row.value.provider, row.value.account_number));
    Ok(result)
}

fn display_key(provider: TrackerProvider, account_number: u16) -> String {
    format!("{}:{account_number}", provider.as_str())
}

pub async fn sync_display_binding(
    pool: &PgPool,
    installation: Uuid,
    provider: TrackerProvider,
    number: u16,
    version: i64,
) -> Result<(), sqlx::Error> {
    if !(1..=9999).contains(&number) || version <= 0 {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO rate_limit_cache (provider, profile_id, quota_binding_version, tracker_installation)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (provider, profile_id) DO UPDATE SET
           quota_binding_version = EXCLUDED.quota_binding_version,
           tracker_installation = EXCLUDED.tracker_installation,
           tracker_available = FALSE, tracker_checked_ms = NULL
         WHERE rate_limit_cache.quota_binding_version < EXCLUDED.quota_binding_version",
    )
    .bind(TRACKER_NAMESPACE)
    .bind(display_key(provider, number))
    .bind(version)
    .bind(installation)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_display_observation(
    pool: &PgPool,
    installation: Uuid,
    provider: TrackerProvider,
    number: u16,
    version: i64,
    observed_ms: i64,
    sample: Option<(i64, &TrackerSample)>,
) -> Result<bool, sqlx::Error> {
    let (captured_ms, sample) = match sample {
        Some((captured_ms, sample))
            if captured_ms > 0
                && captured_ms <= observed_ms
                && sample.provider == provider
                && sample.account_number == number
                && sample.is_valid() =>
        {
            (Some(captured_ms), Some(sample))
        }
        Some(_) => return Ok(false),
        None => (None, None),
    };
    let result = sqlx::query(
        "UPDATE rate_limit_cache SET
            tracker_available = $6::BIGINT IS NOT NULL,
            tracker_checked_ms = $5,
            tracker_sample = COALESCE($7, tracker_sample),
            tracker_captured_ms = COALESCE($6, tracker_captured_ms),
            tracker_binding_version = CASE WHEN $6 IS NULL THEN tracker_binding_version ELSE $3 END
         WHERE provider = $1 AND profile_id = $2
           AND quota_binding_version = $3 AND tracker_installation = $4
           AND (tracker_checked_ms IS NULL OR tracker_checked_ms <= $5)
           AND ($6 IS NULL OR tracker_binding_version IS DISTINCT FROM $3 OR tracker_captured_ms < $6)",
    )
    .bind(TRACKER_NAMESPACE)
    .bind(display_key(provider, number))
    .bind(version)
    .bind(installation)
    .bind(observed_ms)
    .bind(captured_ms)
    .bind(sample.map(Json))
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekly_opus_needs_same_binding_time_window_and_value_to_be_fable() {
        let tracker = TrackerSample {
            provider: TrackerProvider::Claude,
            account_number: 4,
            buckets: vec![
                TrackerBucket::from_remaining(
                    TrackerWindow::WeeklyOpus,
                    Some(0.5),
                    Some(8_000_000),
                )
                .unwrap(),
            ],
        };
        let direct = DirectQuota {
            data: json!({"buckets":[{"name":"7d Fable", "utilization":99.5, "reset":8000}]}),
            source: Some(DirectSource::DirectSubscription),
        };
        let mut row = ProfileQuota {
            provider: "claude".to_string(),
            profile_id: "confirmed".to_string(),
            direct: Some(Observation {
                value: direct,
                available: true,
                captured_ms: 5_000_000,
            }),
            tracker: Some(Observation {
                value: tracker.clone(),
                available: true,
                captured_ms: 5_000_000,
            }),
        };
        assert!(row.corroborates_fable());
        let evidence = tracker.dashboard_buckets(true, row.corroborates_fable());
        assert_eq!(evidence[0]["name"], "7d Fable");
        assert_eq!(evidence[0]["utilization"], 99.5);
        row.direct.as_mut().unwrap().value.data["buckets"][0]["reset"] = json!(8001);
        assert!(!row.corroborates_fable());
        assert!(tracker.dashboard_buckets(true, false).is_empty());
        assert_eq!(
            tracker.dashboard_buckets(false, false)[0]["name"],
            "7d Opus"
        );
        assert!(TrackerBucket::from_remaining(TrackerWindow::Weekly, Some(-0.1), None).is_none());
        assert!(TrackerBucket::from_remaining(TrackerWindow::Weekly, Some(100.1), None).is_none());
    }
}
