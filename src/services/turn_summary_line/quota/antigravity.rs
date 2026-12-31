use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{CACHE, Quota, bucket_window, fresh};

pub(super) struct Sample {
    account: String,
    fetched: DateTime<Utc>,
    gemini: Quota,
    third_party: Quota,
}

impl Sample {
    pub(super) fn observed(
        account: Option<&str>,
        buckets: Option<&[Value]>,
        fetched: DateTime<Utc>,
    ) -> Option<Self> {
        let account = account.filter(|account| !account.trim().is_empty())?;
        let buckets = buckets?;
        let quota = |five, seven| Quota {
            five_hour: bucket_window(buckets, five, fetched),
            seven_day: bucket_window(buckets, seven, fetched),
            fable_seven_day: None,
            codex_blocked_until: None,
            as_of: fetched,
        };
        Some(Self {
            account: account.to_owned(),
            fetched,
            gemini: quota("5h Gemini", "7d Gemini"),
            third_party: quota("5h Claude·GPT", "7d Claude·GPT"),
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
        let (family, model) = model_id?.split_once('-')?;
        if model.is_empty() {
            return None;
        }
        match family {
            "gemini" => self.gemini,
            "claude" | "gpt" => self.third_party,
            _ => return None,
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

pub(super) fn has_capacity(quota: Quota, danger: u64) -> bool {
    [quota.five_hour, quota.seven_day]
        .into_iter()
        .all(|window| {
            window.is_some_and(|window| !window.exhausted && u64::from(window.percent) < danger)
        })
}

pub fn model_has_capacity(model: &str, danger: u64, now: DateTime<Utc>) -> bool {
    let profile = crate::services::provider_auth_profile::DEFAULT_PROFILE_ID;
    for_prompt(Some(profile), Some(model), now).is_some_and(|quota| has_capacity(quota, danger))
}

pub fn any_model_has_capacity(danger: u64, now: DateTime<Utc>) -> bool {
    let Ok(cache) = CACHE.try_read() else {
        return false;
    };
    let Some(sample) = &cache.antigravity else {
        return false;
    };
    sample.account == crate::services::provider_auth_profile::DEFAULT_PROFILE_ID
        && fresh(sample.fetched, now)
        && [sample.gemini, sample.third_party]
            .into_iter()
            .filter_map(|quota| quota.current(now))
            .any(|quota| has_capacity(quota, danger))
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
