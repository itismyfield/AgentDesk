//! Converts Claude OAuth usage responses into rate-limit buckets.

fn push_claude_oauth_usage_bucket(
    buckets: &mut Vec<serde_json::Value>,
    bucket: &serde_json::Value,
    label: &str,
    utilization_field: &str,
) {
    let Some(utilization) = bucket
        .get(utilization_field)
        .and_then(serde_json::Value::as_f64)
    else {
        return;
    };
    let resets_at = bucket
        .get("resets_at")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    // Also report used/limit, but keep the precise `utilization` so the dispatch gate
    // cannot round 99.5% into a false 100% saturation.
    let limit = 100i64;
    let used = utilization.floor().clamp(0.0, 100.0) as i64;
    let reset_ts = chrono::DateTime::parse_from_rfc3339(resets_at)
        .map(|dt| dt.timestamp())
        .unwrap_or(0);

    buckets.push(serde_json::Value::Object(serde_json::Map::from_iter([
        ("name".into(), label.into()),
        ("limit".into(), limit.into()),
        ("used".into(), used.into()),
        ("remaining".into(), (limit - used).into()),
        ("utilization".into(), utilization.into()),
        ("reset".into(), reset_ts.into()),
    ])));
}

pub(super) fn parse_claude_oauth_usage_buckets(data: &serde_json::Value) -> Vec<serde_json::Value> {
    let mut buckets = Vec::new();
    for (key, label) in [("five_hour", "5h"), ("seven_day", "7d")] {
        if let Some(bucket) = data.get(key) {
            push_claude_oauth_usage_bucket(&mut buckets, bucket, label, "utilization");
        }
    }
    if let Some(bucket) = data
        .get("limits")
        .and_then(serde_json::Value::as_array)
        .and_then(|limits| {
            limits.iter().find(|bucket| {
                bucket.get("kind").and_then(serde_json::Value::as_str) == Some("weekly_scoped")
                    && bucket
                        .pointer("/scope/model/display_name")
                        .and_then(serde_json::Value::as_str)
                        == Some("Fable")
                    && bucket
                        .get("percent")
                        .and_then(serde_json::Value::as_f64)
                        .is_some()
            })
        })
    {
        push_claude_oauth_usage_bucket(&mut buckets, bucket, "7d Fable", "percent");
    }
    buckets
}
