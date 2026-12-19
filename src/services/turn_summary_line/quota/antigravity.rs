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
