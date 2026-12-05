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

fn measured_quota_percent(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite() && *value >= 0.0)
}

pub(in crate::server) fn parse_codex_oauth_usage_buckets(
    data: &serde_json::Value,
) -> Vec<serde_json::Value> {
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
                }));
            }
        }
    }

    buckets
}
