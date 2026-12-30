use crate::domain::outbound::port::{DispatchMessagePostError, DispatchMessagePostErrorKind};

use crate::services::chat::http::{relay_message_payload, with_embed};
use adk_runtime::services::discord_http::{discord_api_url, rest_admission::admitted};
use poise::serenity_prelude::MessageFlags;

const DISCORD_RATE_LIMIT_MAX_RETRIES: u32 = 3;
pub const DISCORD_RATE_LIMIT_MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(10);
const DISCORD_RATE_LIMIT_DEFAULT_BACKOFF: std::time::Duration =
    std::time::Duration::from_millis(500);

pub fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<std::time::Duration> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(|seconds| {
            let capped = seconds.min(DISCORD_RATE_LIMIT_MAX_BACKOFF.as_secs_f64());
            std::time::Duration::from_secs_f64(capped)
        })
}

async fn send_with_rate_limit_retry<F>(build: F) -> reqwest::Result<reqwest::Response>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let mut attempt: u32 = 0;
    loop {
        let response = admitted("post", build().send()).await?;
        if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS
            || attempt >= DISCORD_RATE_LIMIT_MAX_RETRIES
        {
            return Ok(response);
        }
        let backoff = parse_retry_after(response.headers())
            .unwrap_or(DISCORD_RATE_LIMIT_DEFAULT_BACKOFF)
            .min(DISCORD_RATE_LIMIT_MAX_BACKOFF);
        attempt += 1;
        tracing::warn!(
            target: "discord::dispatch_transport",
            attempt,
            backoff_ms = backoff.as_millis() as u64,
            "dispatch transport received HTTP 429; backing off then retrying"
        );
        tokio::time::sleep(backoff).await;
    }
}

pub fn is_discord_length_error(status: reqwest::StatusCode, body: &str) -> bool {
    let Ok(body) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    body["errors"]["content"]["_errors"]
        .as_array()
        .is_some_and(|errors| {
            errors
                .iter()
                .filter_map(|error| error["code"].as_str())
                .any(|code| crate::services::chat::http::content_too_long(status, "content", code))
        })
}

pub fn discord_error_code_from_body(body: &str) -> Option<i64> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("code").and_then(|code| code.as_i64()))
}

pub async fn post_raw_message_once(
    client: &reqwest::Client,
    token: &str,
    base_url: &str,
    channel_id: &str,
    message: &str,
    (flags, embed): (MessageFlags, Option<&serde_json::Value>),
) -> Result<String, DispatchMessagePostError> {
    let message_url = discord_api_url(base_url, &format!("/channels/{channel_id}/messages"));
    let payload = with_embed(relay_message_payload(message, flags), embed);
    let response = send_with_rate_limit_retry(|| {
        client
            .post(&message_url)
            .header("Authorization", format!("Bot {}", token))
            .json(&payload)
    })
    .await
    .map_err(|error| {
        DispatchMessagePostError::new(
            DispatchMessagePostErrorKind::Other,
            format!("failed to post dispatch message to {channel_id}: {error}"),
        )
        .with_unsent(error.is_connect() || error.is_builder())
    })?;
    decode_message_response(
        response,
        || format!("failed to post dispatch message to {channel_id}"),
        "message",
        channel_id,
    )
    .await
}

pub async fn edit_raw_message_once(
    client: &reqwest::Client,
    token: &str,
    base_url: &str,
    channel_id: &str,
    message_id: &str,
    content: &str,
    (flags, embed): (MessageFlags, Option<&serde_json::Value>),
) -> Result<String, DispatchMessagePostError> {
    let url = discord_api_url(
        base_url,
        &format!("/channels/{channel_id}/messages/{message_id}"),
    );
    let payload = with_embed(
        serde_json::json!({"content":content,"flags":flags.bits()}),
        embed,
    );
    let response = send_with_rate_limit_retry(|| {
        client
            .patch(&url)
            .header("Authorization", format!("Bot {}", token))
            .json(&payload)
    })
    .await
    .map_err(|error| {
        DispatchMessagePostError::new(
            DispatchMessagePostErrorKind::Other,
            format!("failed to edit dispatch message {message_id}: {error}"),
        )
        .with_unsent(error.is_connect() || error.is_builder())
    })?;

    decode_message_response(
        response,
        || format!("Discord edit failed for message {message_id}"),
        "edit",
        message_id,
    )
    .await
}

async fn decode_message_response(
    response: reqwest::Response,
    http_error: impl FnOnce() -> String,
    kind: &str,
    id: &str,
) -> Result<String, DispatchMessagePostError> {
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let kind = if is_discord_length_error(status, &body) {
            DispatchMessagePostErrorKind::MessageTooLong
        } else {
            DispatchMessagePostErrorKind::Other
        };
        return Err(DispatchMessagePostError::http(
            kind,
            status,
            discord_error_code_from_body(&body),
            format!("{}: {status} {body}", http_error()),
        ));
    }
    let body = response
        .json::<serde_json::Value>()
        .await
        .map_err(|error| {
            DispatchMessagePostError::new(
                DispatchMessagePostErrorKind::Other,
                format!("failed to parse dispatch {kind} response for {id}: {error}"),
            )
        })?;
    body.get("id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string())
        .ok_or_else(|| {
            DispatchMessagePostError::new(
                DispatchMessagePostErrorKind::Other,
                format!("dispatch {kind} response for {id} omitted message id"),
            )
        })
}
