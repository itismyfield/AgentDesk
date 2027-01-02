use crate::domain::ids::ChannelId;
use crate::services::chat::outbound::channel::channel_read;
pub use adk_runtime::services::discord_http::discord_api_base_url as api_base;
use adk_runtime::services::discord_http::{build_discord_reqwest_client, rest_admission::admitted};
use poise::serenity_prelude::Channel;
use serde_json::Value;

pub struct Reader<'a> {
    client: reqwest::Client,
    base: &'a str,
    token: &'a str,
}

pub struct Response {
    pub status: reqwest::StatusCode,
    pub retry_after: Option<String>,
    pub body: Option<Value>,
}

impl<'a> Reader<'a> {
    pub fn new(base: &'a str, token: &'a str) -> Self {
        Self {
            client: build_discord_reqwest_client(),
            base,
            token,
        }
    }

    pub async fn info(&self, channel: ChannelId) -> Result<Response, reqwest::Error> {
        self.read(channel, "", &[]).await
    }

    pub async fn messages(
        &self,
        channel: ChannelId,
        query: &[(&str, String)],
    ) -> Result<Response, reqwest::Error> {
        self.read(channel, "/messages", query).await
    }

    async fn read(
        &self,
        channel: ChannelId,
        suffix: &str,
        query: &[(&str, String)],
    ) -> Result<Response, reqwest::Error> {
        let url = format!("{}/channels/{channel}{suffix}", self.base);
        let mut request = self
            .client
            .get(url)
            .header("Authorization", format!("Bot {}", self.token));
        if !query.is_empty() {
            request = request.query(query);
        }
        let response = admitted("read", request.send()).await?;
        let channel_id = channel.get();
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

        Ok(Response {
            status: upstream_status,
            retry_after,
            body,
        })
    }
}

pub fn record_mapped_channel(channel_id: ChannelId, info: Value) {
    if let Ok(channel) = serde_json::from_value::<Channel>(info) {
        let _ = crate::services::tui_o::cutover::record_discord_channel_read(
            channel_id.get(),
            channel_read(&channel).checked(channel_id),
        );
    }
}
