use super::Buckets;
use crate::server::rate_limit_headers::{parse_header_i64, parse_header_reset};

/// Fetch OpenAI rate limits from the headers of the read-only models endpoint.
pub(super) async fn fetch_openai_rate_limits(api_key: &str) -> anyhow::Result<Buckets> {
    fetch_openai_rate_limits_from("https://api.openai.com", api_key).await
}

pub(super) async fn fetch_openai_rate_limits_from(
    origin: &str,
    api_key: &str,
) -> anyhow::Result<Buckets> {
    let response = reqwest::Client::new()
        .get(format!("{origin}/v1/models"))
        .header("authorization", format!("Bearer {api_key}"))
        .send()
        .await?;

    let headers = response.headers();
    let mut buckets = Vec::new();
    for (name, limit_header, remaining_header, reset_header) in [
        (
            "requests",
            "x-ratelimit-limit-requests",
            "x-ratelimit-remaining-requests",
            "x-ratelimit-reset-requests",
        ),
        (
            "tokens",
            "x-ratelimit-limit-tokens",
            "x-ratelimit-remaining-tokens",
            "x-ratelimit-reset-tokens",
        ),
    ] {
        let Some(limit) = parse_header_i64(headers, limit_header) else {
            continue;
        };
        let remaining = parse_header_i64(headers, remaining_header).unwrap_or(limit);
        buckets.push(serde_json::json!({
            "name": name,
            "limit": limit,
            "used": limit - remaining,
            "remaining": remaining,
            "reset": parse_header_reset(headers, reset_header),
        }));
    }
    Ok(buckets)
}
