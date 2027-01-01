use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{BucketUsage, CACHE, Quota, bucket_usage, fresh};

type Group = [Option<BucketUsage>; 2];

pub(super) struct Sample {
    account: String,
    fetched: DateTime<Utc>,
    gemini: Group,
    third_party: Group,
}

impl Sample {
    pub(super) fn observed(
        account: Option<&str>,
        buckets: Option<&[Value]>,
        fetched: DateTime<Utc>,
    ) -> Option<Self> {
        let account = account.filter(|account| !account.trim().is_empty())?;
        let buckets = buckets?;
        let group = |names: [&str; 2]| names.map(|name| bucket_usage(buckets, name));
        Some(Self {
            account: account.to_owned(),
            fetched,
            gemini: group(["5h Gemini", "7d Gemini"]),
            third_party: group(["5h Claude·GPT", "7d Claude·GPT"]),
        })
    }

    fn group(&self, model_id: &str) -> Option<Group> {
        match model_id.split_once('-')? {
            (_, "") => None,
            ("gemini", _) => Some(self.gemini),
            ("claude" | "gpt", _) => Some(self.third_party),
            _ => None,
        }
    }

    fn at_limit(&self, model: &str, danger: u64, now: DateTime<Utc>) -> bool {
        self.group(model)
            .into_iter()
            .flatten()
            .flatten()
            .any(|usage| {
                usage.reset.is_none_or(|at| at > now) && usage.percent >= danger.min(100) as f64
            })
    }

    pub(super) fn for_prompt(
        &self,
        account: Option<&str>,
        model_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<Quota> {
        if account != Some(self.account.as_str()) || !fresh(self.fetched, now) {
            return None;
        }
        let [five, seven] = self.group(model_id?)?;
        Quota {
            five_hour: five.and_then(|u| u.window(now)),
            seven_day: seven.and_then(|u| u.window(now)),
            ..Quota::default()
        }
        .current(now)
    }
}

pub fn publish(account: Option<&str>, buckets: Option<&[Value]>, fetched: DateTime<Utc>) {
    if let Ok(mut cache) = CACHE.write() {
        cache.antigravity = Sample::observed(account, buckets, fetched);
    }
}

pub fn for_prompt(
    account: Option<&str>,
    model_id: Option<&str>,
    now: DateTime<Utc>,
) -> Option<Quota> {
    CACHE
        .try_read()
        .ok()?
        .antigravity
        .as_ref()?
        .for_prompt(account, model_id, now)
}

fn measured<R>(now: DateTime<Utc>, read: impl FnOnce(&Sample) -> Option<R>) -> Option<R> {
    let cache = CACHE.try_read().ok()?;
    let sample = cache.antigravity.as_ref()?;
    (sample.account == crate::services::provider_auth_profile::DEFAULT_PROFILE_ID
        && fresh(sample.fetched, now))
    .then(|| read(sample))?
}

pub fn model_at_limit(model: &str, danger: u64, now: DateTime<Utc>) -> bool {
    measured(now, |sample| Some(sample.at_limit(model, danger, now))).unwrap_or(false)
}

pub fn model_weekly_lead(model: &str, now: DateTime<Utc>) -> Option<f64> {
    measured(now, |sample| {
        let [_, week] = sample.group(model)?;
        let week = week?;
        crate::services::provider_usage::pressure::weekly_lead(
            week.percent,
            week.reset?.timestamp(),
            now.timestamp(),
        )
    })
}

pub async fn for_recorded_prompt(pool: &sqlx::PgPool, model_id: Option<&str>) -> Option<Quota> {
    let model_id = model_id?;
    let profile = crate::services::provider_auth_profile::DEFAULT_PROFILE_ID;
    let (data, fetched): (String, i64) = sqlx::query_as(
        "SELECT data, fetched_at FROM rate_limit_cache
         WHERE provider = 'antigravity' AND profile_id = $1",
    )
    .bind(profile)
    .fetch_optional(pool)
    .await
    .ok()??;
    let data: Value = serde_json::from_str(&data).ok()?;
    let fetched = DateTime::from_timestamp(fetched, 0)?;
    Sample::observed(Some(profile), Some(data["buckets"].as_array()?), fetched)?.for_prompt(
        Some(profile),
        Some(model_id),
        Utc::now(),
    )
}
