use crate::domain::ids::ChannelId;
use adk_runtime::error::{AppError, AppResult, ErrorCode};
use adk_runtime::services::discord_http::{
    build_discord_reqwest_client, discord_api_base_url, rest_admission::admitted,
};
use axum::http::StatusCode;
use poise::serenity_prelude::Channel;
use serde_json::Value;

pub fn api_base() -> String {
    discord_api_base_url()
}

pub struct ChannelReader {
    client: reqwest::Client,
}

impl ChannelReader {
    pub fn connect() -> Self {
        Self {
            client: build_discord_reqwest_client(),
        }
    }

    pub async fn channel_info(
        &self,
        api_base: &str,
        token: &str,
        channel_id: ChannelId,
    ) -> AppResult<Value> {
        let url = format!("{api_base}/channels/{}", channel_id.get());
        let response = admitted("read", discord_get(&self.client, &url, token).send())
            .await
            .map_err(|_| request_failed())?;
        let value = discord_read_outcome(channel_id.get(), response).await?;
        if !value.is_object() {
            return Err(decode_failed());
        }
        Ok(value)
    }
}

fn discord_error(status: StatusCode, message: impl Into<String>) -> AppError {
    AppError::new(status, ErrorCode::Discord, message)
}

fn request_failed() -> AppError {
    discord_error(StatusCode::BAD_GATEWAY, "discord request failed")
}

fn decode_failed() -> AppError {
    discord_error(StatusCode::BAD_GATEWAY, "discord response decode failed")
}

pub fn record_mapped_channel(channel_id: ChannelId, info: Value) {
    if let Ok(channel) = serde_json::from_value::<Channel>(info) {
        let _ = adk_runtime::services::tui_o::cutover::record_discord_channel_read(
            channel_id.get(),
            adk_chat::services::chat::outbound::channel::channel_read(&channel).checked(channel_id),
        );
    }
}

fn discord_get(client: &reqwest::Client, url: &str, token: &str) -> reqwest::RequestBuilder {
    client
        .get(url)
        .header("Authorization", format!("Bot {token}"))
}

pub async fn fetch_channel_messages(
    channel_id: u64,
    api_base: &str,
    token: &str,
    query_params: &[(&str, String)],
) -> AppResult<Value> {
    let client = build_discord_reqwest_client();
    let url = format!("{api_base}/channels/{channel_id}/messages");
    let read = discord_get(&client, &url, token).query(query_params);
    let response = admitted("read", read.send()).await.map_err(|error| {
        tracing::warn!(
            channel_id,
            error = %error,
            "[#2723] channel_messages discord request failed"
        );
        request_failed()
    })?;
    let status = response.status();
    let body = discord_read_outcome(channel_id, response).await?;
    if !body.is_array() {
        return Err(discord_error(
            StatusCode::BAD_GATEWAY,
            "discord returned a non-array message list",
        )
        .with_context("upstream_status", status.as_u16()));
    }
    Ok(body)
}

async fn discord_read_outcome(channel_id: u64, response: reqwest::Response) -> AppResult<Value> {
    let upstream_status = response.status();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|h| h.to_str().ok())
            .map(|s| s.to_string())
    };
    let rate_remaining = header("x-ratelimit-remaining");
    let rate_reset_after = header("x-ratelimit-reset-after");
    let retry_after = header("retry-after");

    let body = match response.json::<serde_json::Value>().await {
        Ok(data) => Some(data),
        Err(error) => {
            tracing::warn!(
                channel_id,
                status = %upstream_status,
                error = %error,
                "[#2723] channel_messages discord response decode failed"
            );
            None
        }
    };

    let count = body
        .as_ref()
        .and_then(|body| body.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    tracing::info!(
        channel_id,
        status = %upstream_status,
        count,
        rate_remaining = rate_remaining.as_deref().unwrap_or(""),
        rate_reset_after = rate_reset_after.as_deref().unwrap_or(""),
        "[#2723] channel_messages ← upstream"
    );

    interpret_discord_response(upstream_status, retry_after.as_deref(), body)
}

fn interpret_discord_response(
    upstream_status: StatusCode,
    retry_after: Option<&str>,
    body: Option<Value>,
) -> AppResult<Value> {
    if !upstream_status.is_success() {
        let status = if upstream_status.is_client_error() || upstream_status.is_server_error() {
            upstream_status
        } else {
            StatusCode::BAD_GATEWAY
        };
        let retry_hint = retry_after.and_then(retry_after_seconds).or_else(|| {
            body.as_ref()
                .and_then(|body| body.get("retry_after"))
                .and_then(json_retry_after_seconds)
        });
        let code = upstream_status.as_u16();
        let mut error = discord_error(status, format!("discord upstream returned {code}"))
            .with_context("upstream_status", code);
        if let Some(retry_hint) = retry_hint {
            error = error.with_context("retry_after", retry_hint);
        }
        return Err(error);
    }

    body.ok_or_else(decode_failed)
}

fn retry_after_seconds(raw: &str) -> Option<f64> {
    let raw = raw.trim();
    if let Ok(seconds) = raw.parse::<f64>() {
        return (seconds.is_finite() && seconds >= 0.0).then_some(seconds);
    }
    let at = chrono::DateTime::parse_from_rfc2822(raw)
        .map(|at| at.timestamp())
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(raw, "%a, %d %b %Y %H:%M:%S GMT")
                .map(|at| at.and_utc().timestamp())
        })
        .ok()?;
    Some(((at - chrono::Utc::now().timestamp()) as f64).max(0.0))
}

fn json_retry_after_seconds(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0),
        Value::String(raw) => retry_after_seconds(raw),
        _ => None,
    }
}

#[cfg(all(debug_assertions, target_os = "linux"))]
pub async fn verify_proxy_gateway(rejected: &'static str) -> Result<(), &'static str> {
    let origin = adk_runtime::services::discord_http::discord_proxy_origin()?.ok_or(rejected)?;
    let reply = build_discord_reqwest_client()
        .get(format!("{origin}/api/v10/gateway"))
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
        .map_err(|_| rejected)?;
    if !reply.status().is_success() {
        return Err(rejected);
    }
    let data: serde_json::Value = reply.json().await.map_err(|_| rejected)?;
    let gateway = adk_runtime::services::discord_http::validated_gateway_url(data["url"].as_str().ok_or(rejected)?)?;
    let authority = origin.strip_prefix("http://").ok_or(rejected)?;
    if gateway != format!("ws://{authority}/gateway") {
        return Err(rejected);
    }
    Ok(())
}
