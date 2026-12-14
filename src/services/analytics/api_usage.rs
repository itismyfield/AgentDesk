use super::dto::RateLimitsResponse;
use crate::services::provider_usage::quota_sources::{SelectedSource, choose, read_quota_rows};
use serde_json::{Value, json};
use sqlx::PgPool;

pub async fn rate_limits_pg(pool: &PgPool, now: i64) -> RateLimitsResponse {
    let mut result = RateLimitsResponse {
        providers: Vec::new(),
        tracker_accounts: Vec::new(),
    };
    let Ok(rows) = read_quota_rows(pool).await else {
        return result;
    };
    let stale_sec = crate::services::provider_usage::policy::effective_stale_sec_pg(pool)
        .await
        .unwrap_or_else(crate::services::provider_usage::policy::stale_sec);
    let now_ms = now.saturating_mul(1_000);

    for row in rows.profiles {
        let profile_id = normalize_profile_id(Some(&row.profile_id));
        let Some((selected, stale)) =
            choose(row.direct.as_ref(), row.tracker.as_ref(), now_ms, stale_sec)
        else {
            continue;
        };
        let account_number = row
            .tracker
            .as_ref()
            .map(|sample| sample.value.account_number);
        let corroborates_fable = row.corroborates_fable();
        let payload = match selected {
            SelectedSource::Tracker => row.tracker.map(|sample| {
                json!({
                    "provider": row.provider,
                    "profile_id": profile_id,
                    "account_number": sample.value.account_number,
                    "buckets": sample.value.dashboard_buckets(false, corroborates_fable),
                    "fetched_at": sample.fetched_at(),
                    "stale": stale,
                    "source": "ai_limits_tracker",
                    "unsupported": false,
                    "reason": null,
                })
            }),
            SelectedSource::Direct => row.direct.map(|sample| {
                let unsupported = sample.value.data.get("unsupported").and_then(Value::as_bool).unwrap_or(false);
                let stale = if unsupported {
                    now.saturating_sub(sample.fetched_at()) > stale_sec
                } else {
                    stale
                };
                let mut payload = json!({
                    "provider": row.provider,
                    "profile_id": profile_id,
                    "buckets": sample.value.data.get("buckets").and_then(Value::as_array).cloned().unwrap_or_default(),
                    "fetched_at": sample.fetched_at(),
                    "stale": stale,
                    "source": sample.value.source,
                    "unsupported": unsupported,
                    "reason": sample.value.data.get("reason").and_then(Value::as_str),
                });
                if let Some(account_number) = account_number {
                    payload["account_number"] = json!(account_number);
                }
                payload
            }),
        };
        result.providers.extend(payload);
    }
    sort_provider_payloads(&mut result.providers);

    for sample in rows.display_only {
        let Some((_, stale)) = choose::<(), _>(None, Some(&sample), now_ms, stale_sec) else {
            continue;
        };
        result.tracker_accounts.push(json!({
            "provider": sample.value.provider,
            "account_number": sample.value.account_number,
            "buckets": sample.value.dashboard_buckets(false, false),
            "fetched_at": sample.fetched_at(),
            "stale": stale,
            "source": "ai_limits_tracker",
        }));
    }
    result
}

pub async fn build_rate_limit_provider_payloads_pg(pool: &PgPool, now: i64) -> Vec<Value> {
    rate_limits_pg(pool, now).await.providers
}

pub(crate) fn normalize_profile_id(value: Option<&str>) -> String {
    match value.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => value.to_string(),
        None => "default".to_string(),
    }
}

fn sort_provider_payloads(providers: &mut [Value]) {
    providers.sort_by(|left, right| {
        provider_sort_key(
            left.get("provider")
                .and_then(|value| value.as_str())
                .unwrap_or_default(),
        )
        .cmp(&provider_sort_key(
            right
                .get("provider")
                .and_then(|value| value.as_str())
                .unwrap_or_default(),
        ))
        .then_with(|| profile_sort_key(left).cmp(&profile_sort_key(right)))
    });
}

fn profile_sort_key(entry: &Value) -> (u8, String) {
    let profile_id = normalize_profile_id(entry.get("profile_id").and_then(Value::as_str));
    if profile_id == "default" {
        (0, profile_id)
    } else {
        (1, profile_id)
    }
}

fn provider_sort_key(provider: &str) -> u8 {
    match provider.to_lowercase().as_str() {
        "claude" => 0,
        "codex" => 1,
        _ => 9,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_provider_payloads_uses_stable_dashboard_order() {
        let mut providers = vec![
            json!({"provider": "other"}),
            json!({"provider": "codex"}),
            json!({"provider": "claude"}),
        ];

        sort_provider_payloads(&mut providers);

        let order = providers
            .iter()
            .map(|entry| entry["provider"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(order, vec!["claude", "codex", "other"]);
    }

    #[test]
    fn test_011_missing_profile_id_reads_as_default() {
        assert_eq!(normalize_profile_id(None), "default");
        assert_eq!(normalize_profile_id(Some("")), "default");
        assert_eq!(normalize_profile_id(Some("  ")), "default");
        assert_eq!(normalize_profile_id(Some("work")), "work");
        let mut providers = vec![
            json!({"provider": "claude", "profile_id": "work"}),
            json!({"provider": "claude", "profile_id": "default"}),
        ];
        sort_provider_payloads(&mut providers);
        assert_eq!(providers[0]["profile_id"], "default");
        assert_eq!(providers[1]["profile_id"], "work");
    }
}
