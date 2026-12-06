use reqwest::header::HeaderMap;
use serde_json::{Map, Value};

use super::super::rate_limit_headers::{parse_header_i64, parse_header_reset};

/// Fetch rate limits from the OpenAI API via the models endpoint (free, read-only).
/// Parses `x-ratelimit-*` response headers into bucket format.
pub(super) async fn fetch_openai_rate_limits(api_key: &str) -> Result<Vec<Value>, anyhow::Error> {
    let client = reqwest::Client::new();
    let resp = client
        .get("https://api.openai.com/v1/models")
        .header("authorization", ["Bearer ", api_key].concat())
        .send()
        .await?;

    let headers = resp.headers().clone();
    Ok(buckets_from_headers(&headers))
}

pub(super) fn buckets_from_headers(headers: &HeaderMap) -> Vec<Value> {
    let mut buckets = Vec::new();

    if let Some(limit) = parse_header_i64(headers, "x-ratelimit-limit-requests") {
        let remaining =
            parse_header_i64(headers, "x-ratelimit-remaining-requests").unwrap_or(limit);
        let reset = parse_header_reset(headers, "x-ratelimit-reset-requests");
        buckets.push(bucket("requests", limit, remaining, reset));
    }

    if let Some(limit) = parse_header_i64(headers, "x-ratelimit-limit-tokens") {
        let remaining = parse_header_i64(headers, "x-ratelimit-remaining-tokens").unwrap_or(limit);
        let reset = parse_header_reset(headers, "x-ratelimit-reset-tokens");
        buckets.push(bucket("tokens", limit, remaining, reset));
    }

    buckets
}

fn bucket(name: &str, limit: i64, remaining: i64, reset: i64) -> Value {
    Value::Object(Map::from_iter([
        ("name".into(), name.into()),
        ("limit".into(), limit.into()),
        ("used".into(), (limit - remaining).into()),
        ("remaining".into(), remaining.into()),
        ("reset".into(), reset.into()),
    ]))
}
