//! Test-only Discord REST recorder for the O-owned body cuts: records every request and its
//! `content`, answers POST/PATCH with a message, DELETE with 204 and, if asked, GET or PATCH
//! with 404 Unknown Message.

use std::sync::{Arc, Mutex};

use poise::serenity_prelude as serenity;

use axum::{
    Json, Router,
    body::Bytes,
    http::{Method, StatusCode, Uri},
    response::IntoResponse,
    routing::any,
};

#[derive(Clone, Debug)]
pub struct Call {
    pub content: Option<String>,
    /// The request's method and path, so a test can tell which channel a call wrote.
    #[cfg(unix)]
    pub route: String,
    /// The message a send replied to, from its `message_reference`.
    pub reply_to: Option<String>,
}

pub struct DiscordRecorder {
    pub http: Arc<serenity::Http>,
    calls: Arc<Mutex<Vec<Call>>>,
    server: tokio::task::AbortHandle,
}

impl DiscordRecorder {
    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    /// Every body text the code under test tried to show.
    pub fn contents(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter_map(|call| call.content)
            .collect()
    }
}

impl Drop for DiscordRecorder {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub async fn start(channel_id: u64) -> DiscordRecorder {
    start_with(channel_id, false).await
}

type Rejection = (StatusCode, &'static str);
const UNKNOWN_MESSAGE: Rejection = (
    StatusCode::NOT_FOUND,
    r#"{"message":"Unknown Message","code":10008}"#,
);

/// `gone_messages` answers every GET with 404, so a probed anchor reads as deleted.
pub(in crate::services::discord) async fn start_with(
    channel_id: u64,
    gone_messages: bool,
) -> DiscordRecorder {
    let calls: Arc<Mutex<Vec<Call>>> = Arc::default();
    let next_id = Arc::new(std::sync::atomic::AtomicU64::new(900_001));
    let recorded = calls.clone();
    let app = Router::new().fallback(any(move |method: Method, uri: Uri, body: Bytes| {
        let (recorded, next_id) = (recorded.clone(), next_id.clone());
        async move {
            let payload: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            let content = payload["content"].as_str().map(str::to_owned);
            let reply_to = payload["message_reference"]["message_id"].as_str();
            recorded.lock().unwrap().push(Call {
                content: content.clone(),
                reply_to: reply_to.map(str::to_owned),
                #[cfg(unix)]
                route: format!("{method} {}", uri.path()),
            });
            if method == Method::DELETE {
                return (StatusCode::NO_CONTENT, String::new()).into_response();
            }
            if gone_messages && method == Method::GET {
                return (UNKNOWN_MESSAGE.0, UNKNOWN_MESSAGE.1).into_response();
            }
            let path_id = uri.path().rsplit('/').next().and_then(|id| id.parse().ok());
            let id = match method {
                Method::POST => next_id.fetch_add(1, std::sync::atomic::Ordering::AcqRel),
                _ => path_id.unwrap_or(900_000),
            };
            Json(serde_json::json!({
                "id": id.to_string(), "channel_id": channel_id.to_string(),
                "content": content.unwrap_or_default(),
                "author": {"id":"1","username":"t","discriminator":"0001","avatar":null},
                "timestamp":"2026-09-27T00:00:00+00:00", "edited_timestamp":null,
                "tts":false, "mention_everyone":false, "mentions":[], "mention_roles":[],
                "attachments":[], "embeds":[], "pinned":false, "type":0
            }))
            .into_response()
        }
    }));
    let (base, server) =
        crate::services::discord::test_fixtures::discord_http::serve_recording_rest(app).await;
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(base)
            .ratelimiter_disabled(true)
            .build(),
    );
    DiscordRecorder {
        http,
        calls,
        server: server.abort_handle(),
    }
}
