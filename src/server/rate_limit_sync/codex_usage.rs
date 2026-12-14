use crate::server::measured_quota_percent;

pub(in crate::server) async fn fetch_codex_oauth_usage(
    token: &str,
) -> Result<Vec<serde_json::Value>, anyhow::Error> {
    let client = reqwest::Client::new();
    let resp = client
        .get("https://chatgpt.com/backend-api/codex/usage")
        .header("authorization", format!("Bearer {token}"))
        .header("user-agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .header("accept", "application/json")
        .send()
        .await?;

    if !resp.status().is_success() {
        return Err(anyhow::anyhow!(
            "Codex usage API returned {}",
            resp.status()
        ));
    }

    let data: serde_json::Value = resp.json().await?;
    Ok(parse_codex_oauth_usage_buckets(&data))
}

pub(super) fn parse_codex_oauth_usage_buckets(data: &serde_json::Value) -> Vec<serde_json::Value> {
    let mut buckets = Vec::new();

    if let Some(rl) = data.get("rate_limit") {
        for (window_key, default_label) in [("primary_window", "5h"), ("secondary_window", "7d")] {
            if let Some(window) = rl.get(window_key).filter(|window| window.is_object()) {
                let used_percent = measured_quota_percent(window["used_percent"].as_f64());
                let window_seconds = window.get("limit_window_seconds").and_then(|v| v.as_i64());
                let reset_at = window["reset_at"].as_i64().filter(|value| {
                    *value > 0 && chrono::DateTime::from_timestamp(*value, 0).is_some()
                });

                let label = match window_seconds {
                    Some(1..=18_000) => "5h",
                    Some(18_001..=86_400) => "1d",
                    Some(86_401..) => "7d",
                    _ => default_label,
                };

                let limit = 100i64;
                let used = used_percent.map(|value| value.round() as i64);

                buckets.push(serde_json::json!({
                    "name": label,
                    "limit": limit,
                    "used": used,
                    "remaining": used.map(|value| limit - value),
                    "reset": reset_at,
                    "utilization": used_percent,
                }));
            }
        }
    }

    buckets
}

#[cfg(test)]
mod codex_oauth_usage_tests {
    use super::parse_codex_oauth_usage_buckets;
    use serde_json::json;

    #[test]
    fn quota_contract_preserves_measured_zero_and_unknown_usage() {
        let buckets = parse_codex_oauth_usage_buckets(&json!({"rate_limit": {
            "primary_window": {"limit_window_seconds": 18000, "used_percent": 0, "reset_at": 1796342400},
            "secondary_window": {"limit_window_seconds": 604800, "reset_at": 0}
        }}));
        assert_eq!(
            buckets,
            vec![
                json!({"name":"5h", "limit":100, "used":0, "remaining":100, "reset":1796342400, "utilization":0.0}),
                json!({"name":"7d", "limit":100, "used":null, "remaining":null, "reset":null, "utilization":null}),
            ]
        );
        let near_limit = parse_codex_oauth_usage_buckets(&json!({"rate_limit": {
            "primary_window": {"limit_window_seconds": 18000, "used_percent": 99.5}
        }}));
        assert_eq!(near_limit[0]["utilization"], 99.5);
    }
}
