use super::dto::RateLimitsResponse;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

pub async fn rate_limits_pg(pool: &PgPool, now: i64) -> RateLimitsResponse {
    RateLimitsResponse {
        providers: build_rate_limit_provider_payloads_pg(pool, now).await,
    }
}

pub async fn build_rate_limit_provider_payloads_pg(pool: &PgPool, now: i64) -> Vec<Value> {
    let stale_sec = crate::services::provider_usage::policy::effective_stale_sec_pg(pool)
        .await
        .unwrap_or_else(crate::services::provider_usage::policy::stale_sec);

    let rows = match sqlx::query(
        "SELECT provider, COALESCE(profile_id, 'default') AS profile_id, data, fetched_at
         FROM rate_limit_cache
         ORDER BY provider, profile_id",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return Vec::new(),
    };

    let mut providers = Vec::new();

    for row in rows {
        let provider = match row.try_get::<String, _>("provider") {
            Ok(provider) if crate::domain::provider::retired_provider_id(&provider).is_none() => {
                provider
            }
            _ => continue,
        };
        let data = match row.try_get::<String, _>("data") {
            Ok(data) => data,
            Err(_) => continue,
        };
        let fetched_at = match row.try_get::<i64, _>("fetched_at") {
            Ok(fetched_at) => fetched_at,
            Err(_) => continue,
        };
        let profile_id =
            normalize_profile_id(row.try_get::<String, _>("profile_id").ok().as_deref());

        let parsed: Value = match serde_json::from_str(&data) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };
        let buckets = parsed
            .get("buckets")
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        let unsupported = parsed
            .get("unsupported")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let reason = parsed
            .get("reason")
            .and_then(|value| value.as_str())
            .map(str::to_string);
        let stale = (now - fetched_at) > stale_sec;
        providers.push(json!({
            "provider": provider,
            "profile_id": profile_id,
            "buckets": buckets,
            "fetched_at": fetched_at,
            "stale": stale,
            "unsupported": unsupported,
            "reason": reason,
        }));
    }

    sort_provider_payloads(&mut providers);
    providers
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
