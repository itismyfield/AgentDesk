use adk_runtime::services::discord_http::{discord_api_base_url, rest_admission::admitted};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
};
use poise::serenity_prelude::{Channel, ChannelId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::num::NonZeroU64;
use std::time::Duration;

use axum::Json;

use super::AppState;
use super::respond::{Reply, ok, present};
use crate::db::agents::load_all_agent_channel_bindings_pg;
use crate::error::{AppError, AppResult, ErrorCode};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct DiscordBindingsResponse {
    bindings: Vec<DiscordBinding>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct DiscordBinding {
    #[serde(rename = "agentId")]
    agent_id: String,
    #[serde(rename = "channelId")]
    channel_id: Option<String>,
    #[serde(rename = "counterModelChannelId")]
    counter_model_channel_id: Option<String>,
    provider: Option<String>,
    discord_channel_id: Option<String>,
    discord_channel_alt: Option<String>,
    discord_channel_cc: Option<String>,
    discord_channel_cdx: Option<String>,
    source: &'static str,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize, Deserialize)]
pub struct DiscordChannelInfo {
    #[cfg_attr(test, ts(optional))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    id: Option<Option<String>>,
    #[cfg_attr(test, ts(optional))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    guild_id: Option<Option<String>>,
    #[cfg_attr(test, ts(optional))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    name: Option<Option<String>>,
    #[cfg_attr(test, ts(optional))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    parent_id: Option<Option<String>>,
    #[serde(rename = "type")]
    #[cfg_attr(test, ts(optional))]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    channel_type: Option<Option<u64>>,
    #[serde(flatten)]
    #[cfg_attr(test, ts(skip))]
    rest: serde_json::Map<String, Value>,
}

pub async fn list_bindings(
    State(state): State<AppState>,
) -> AppResult<Json<DiscordBindingsResponse>> {
    let mut bindings = Vec::new();
    if let Some(pool) = state.pg_pool_ref() {
        bindings = load_all_agent_channel_bindings_pg(pool)
            .await
            .map_err(|error| AppError::internal(format!("pg query failed: {error}")))?
            .into_iter()
            .filter(|(_, b)| {
                b.discord_channel_id.is_some()
                    || b.discord_channel_alt.is_some()
                    || b.discord_channel_cc.is_some()
                    || b.discord_channel_cdx.is_some()
            })
            .map(|(agent_id, b)| DiscordBinding {
                agent_id,
                channel_id: b.primary_channel(),
                counter_model_channel_id: b.counter_model_channel(),
                provider: b.provider,
                discord_channel_id: b.discord_channel_id,
                discord_channel_alt: b.discord_channel_alt,
                discord_channel_cc: b.discord_channel_cc,
                discord_channel_cdx: b.discord_channel_cdx,
                source: "config",
            })
            .collect();
    }
    Ok(Json(DiscordBindingsResponse { bindings }))
}

#[derive(Debug, Deserialize)]
pub struct MessagesQuery {
    pub limit: Option<u32>,
    pub before: Option<String>,
    pub after: Option<String>,
}

fn parse_channel_id(raw: &str) -> AppResult<ChannelId> {
    raw.parse::<u64>()
        .map(ChannelId::new)
        .map_err(|_| AppError::bad_request("invalid channel id"))
}

async fn ensure_channel_read_allowed(
    read: &DiscordRead<'_>,
    channel_id: ChannelId,
    message_read_channel_ids: &[NonZeroU64],
) -> AppResult<()> {
    if (read.mapped)(channel_id, None) {
        return Ok(());
    }

    let token = (read.token)().ok_or_else(not_role_mapped)?;

    let client = adk_runtime::services::discord_http::build_discord_reqwest_client();
    let channel_info = fetch_discord_channel_info(&client, read.api_base, &token, channel_id).await;
    let channel_name = channel_info.as_ref().and_then(discord_channel_name);

    if (read.mapped)(channel_id, channel_name) {
        record_mapped_channel(channel_id, channel_info);
        return Ok(());
    }

    if let Some(parent_id) = channel_info.as_ref().and_then(thread_parent_id) {
        let parent_info =
            fetch_discord_channel_info(&client, read.api_base, &token, parent_id).await;
        let parent_name = parent_info.as_ref().and_then(discord_channel_name);
        if (read.mapped)(parent_id, parent_name) {
            record_mapped_channel(channel_id, channel_info);
            return Ok(());
        }
    };

    if message_read_channel_ids
        .iter()
        .any(|id| id.get() == channel_id.get())
    {
        return Ok(());
    }

    Err(not_role_mapped())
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

fn not_role_mapped() -> AppError {
    discord_error(StatusCode::FORBIDDEN, "channel not in role-map")
}

fn record_mapped_channel(channel_id: ChannelId, info: Option<Value>) {
    if let Some(info) = info
        && let Ok(channel) = serde_json::from_value::<Channel>(info)
    {
        let _ = crate::services::tui_o::cutover::record_discord_channel_read(
            channel_id.get(),
            Ok(&channel),
        );
    }
}

fn discord_get(client: &reqwest::Client, url: &str, token: &str) -> reqwest::RequestBuilder {
    client
        .get(url)
        .header("Authorization", format!("Bot {token}"))
}

async fn fetch_discord_channel_info(
    client: &reqwest::Client,
    api_base: &str,
    token: &str,
    channel_id: ChannelId,
) -> Option<Value> {
    let url = format!("{api_base}/channels/{}", channel_id.get());
    admitted("read", discord_get(client, &url, token).send())
        .await
        .ok()
        .filter(|resp| resp.status().is_success())?
        .json::<Value>()
        .await
        .ok()
}

fn discord_channel_name(payload: &Value) -> Option<&str> {
    payload.get("name").and_then(Value::as_str)
}

fn thread_parent_id(payload: &Value) -> Option<ChannelId> {
    let is_thread = matches!(
        payload.get("type").and_then(|value| value.as_u64()),
        Some(10 | 11 | 12)
    );
    if !is_thread {
        return None;
    }

    payload
        .get("parent_id")
        .and_then(|value| value.as_str())
        .and_then(|raw| raw.parse::<u64>().ok())
        .map(ChannelId::new)
}

pub async fn channel_messages(
    State(state): State<AppState>,
    Path(channel_id_raw): Path<String>,
    Query(params): Query<MessagesQuery>,
) -> AppResult<Reply> {
    let channel_id = parse_channel_id(&channel_id_raw)?;
    let config = crate::config::snapshot().unwrap_or(state.config);
    read_channel_messages(
        &DiscordRead::live(&discord_api_base_url()),
        channel_id,
        &params,
        &config.discord.message_read_channel_ids,
    )
    .await
}

pub(crate) async fn read_channel_messages_direct(
    channel_id: &str,
    params: &MessagesQuery,
) -> AppResult<Reply> {
    read_channel_messages(
        &DiscordRead::live(&discord_api_base_url()),
        parse_channel_id(channel_id)?,
        params,
        &[],
    )
    .await
}

struct DiscordRead<'a> {
    api_base: &'a str,
    deadline: Duration,
    token: fn() -> Option<String>,
    mapped: fn(ChannelId, Option<&str>) -> bool,
}

impl<'a> DiscordRead<'a> {
    fn live(api_base: &'a str) -> Self {
        Self {
            api_base,
            deadline: Duration::from_secs(10),
            token: live_command_token,
            mapped: live_role_mapped,
        }
    }
}

fn token_missing() -> AppError {
    AppError::internal("command bot token not found").with_code(ErrorCode::Discord)
}

fn live_command_token() -> Option<String> {
    crate::credential::read_utility_bot_token(crate::domain::bot_role::UtilityBotRole::Command)
}

fn live_role_mapped(channel_id: ChannelId, channel_name: Option<&str>) -> bool {
    crate::services::discord::direct_channel_role_binding(channel_id, channel_name).is_some()
}

async fn read_channel_messages(
    read: &DiscordRead<'_>,
    channel_id: ChannelId,
    params: &MessagesQuery,
    message_read_channel_ids: &[NonZeroU64],
) -> AppResult<Reply> {
    let work = async {
        ensure_channel_read_allowed(read, channel_id, message_read_channel_ids).await?;

        let token = (read.token)().ok_or_else(token_missing)?;

        let limit = params.limit.unwrap_or(10).min(100);

        let mut query_params: Vec<(&str, String)> = vec![("limit", limit.to_string())];
        if let Some(before) = params.before.as_ref().and_then(snowflake_or_none) {
            query_params.push(("before", before));
        }
        if let Some(after) = params.after.as_ref().and_then(snowflake_or_none) {
            query_params.push(("after", after));
        }

        let url = format!("{}/channels/{}/messages", read.api_base, channel_id.get());

        tracing::info!(
            channel_id = channel_id.get(),
            limit,
            before = params.before.as_deref().unwrap_or(""),
            after = params.after.as_deref().unwrap_or(""),
            "[#2723] channel_messages → upstream"
        );

        fetch_channel_messages(channel_id.get(), &url, &token, &query_params).await
    };
    let messages = tokio::time::timeout(read.deadline, work)
        .await
        .unwrap_or_else(|_| Err(channel_messages_timed_out(channel_id.get())))?;
    Ok(ok(json!({"messages": messages})))
}

async fn fetch_channel_messages(
    channel_id: u64,
    url: &str,
    token: &str,
    query_params: &[(&str, String)],
) -> AppResult<Value> {
    let client = adk_runtime::services::discord_http::build_discord_reqwest_client();
    let read = discord_get(&client, url, token).query(query_params);
    let response = admitted("read", read.send()).await.map_err(|error| {
        tracing::warn!(
            channel_id,
            error = %error,
            "[#2723] channel_messages discord request failed"
        );
        request_failed()
    })?;
    channel_messages_outcome(channel_id, response).await
}

fn channel_messages_timed_out(channel_id: u64) -> AppError {
    tracing::warn!(channel_id, "channel_messages discord request timed out");
    discord_error(StatusCode::GATEWAY_TIMEOUT, "discord request timed out")
}

async fn channel_messages_outcome(
    channel_id: u64,
    response: reqwest::Response,
) -> AppResult<Value> {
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

    interpret_channel_messages_response(upstream_status, retry_after.as_deref(), body)
}

fn interpret_channel_messages_response(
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

    let Some(body) = body else {
        return Err(decode_failed());
    };

    if !body.is_array() {
        return Err(discord_error(
            StatusCode::BAD_GATEWAY,
            "discord returned a non-array message list",
        )
        .with_context("upstream_status", upstream_status.as_u16()));
    }

    Ok(body)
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

fn snowflake_or_none(value: &String) -> Option<String> {
    let trimmed = value.trim();
    if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

pub async fn channel_info(
    Path(channel_id_raw): Path<String>,
) -> AppResult<Json<DiscordChannelInfo>> {
    let channel_id = parse_channel_id(&channel_id_raw)?;
    let base = discord_api_base_url();
    ensure_channel_read_allowed(&DiscordRead::live(&base), channel_id, &[]).await?;

    let token = live_command_token().ok_or_else(token_missing)?;
    let url = format!("{base}/channels/{}", channel_id.get());
    let client = adk_runtime::services::discord_http::build_discord_reqwest_client();
    admitted("read", discord_get(&client, &url, &token).send())
        .await
        .map_err(|_| request_failed())?
        .json::<DiscordChannelInfo>()
        .await
        .map(Json)
        .map_err(|_| decode_failed())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;

    #[test]
    fn dashboard_channel_projection_preserves_absence_null_and_foreign_fields() {
        for body in [
            json!({"id":"42","guild_id":"7","type":11,"parent_id":null,"thread_metadata":{"archived":true}}),
            json!({"code":10003,"message":"Unknown Channel"}),
        ] {
            let info: DiscordChannelInfo = serde_json::from_value(body.clone()).unwrap();
            assert_eq!(serde_json::to_value(info).unwrap(), body);
        }
    }

    #[test]
    fn snowflake_or_none_rejects_injection_attempts() {
        assert_eq!(snowflake_or_none(&"123&malicious=1".to_string()), None);
        assert_eq!(snowflake_or_none(&"12 OR 1=1".to_string()), None);
        assert_eq!(snowflake_or_none(&"123abc".to_string()), None);
        assert_eq!(snowflake_or_none(&"".to_string()), None);
    }

    async fn stub_upstream(raw: &'static [u8]) -> reqwest::Response {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind stub upstream");
        let addr = listener.local_addr().expect("stub upstream address");
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept stub request");
            let _ = socket.read(&mut [0u8; 1024]).await;
            let _ = socket.write_all(raw).await;
        });

        reqwest::Client::new()
            .get(format!("http://{addr}/messages"))
            .send()
            .await
            .expect("stub upstream response")
    }

    type Route = (&'static str, u64, &'static [u8]);
    const STALL: &[u8] = b"";
    const PARTIAL: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{";
    const THREAD: &[u8] =
        b"HTTP/1.1 200 OK\r\nContent-Length: 28\r\n\r\n{\"type\":11,\"parent_id\":\"22\"}";
    const PLAIN: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{\"name\":\"p\"}";
    const MSGS: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n[{\"id\":\"1\"}]";

    async fn serve_routes(routes: &'static [Route]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    while let Ok(n @ 1..) = socket.read(&mut buf).await {
                        let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                        let path = head.split([' ', '?']).nth(1).unwrap_or("");
                        let Some((_, delay, raw)) = routes.iter().find(|r| r.0 == path) else {
                            return;
                        };
                        tokio::time::sleep(Duration::from_millis(*delay)).await;
                        let _ = socket.write_all(raw).await;
                    }
                });
            }
        });
        format!("http://{addr}")
    }

    async fn read_status(
        base: &str,
        channel: u64,
        deadline_ms: u64,
    ) -> Option<(StatusCode, ErrorCode)> {
        let read = DiscordRead {
            api_base: base,
            deadline: Duration::from_millis(deadline_ms),
            token: || Some("token".to_string()),
            mapped: |id, _| id.get() == 22,
        };
        let query = MessagesQuery {
            limit: None,
            before: None,
            after: None,
        };
        let outcome = read_channel_messages(&read, ChannelId::new(channel), &query, &[]);
        let outcome = tokio::time::timeout(Duration::from_secs(5), outcome).await;
        outcome
            .expect("the read deadline must end the request")
            .err()
            .map(|e| (e.status(), e.code()))
    }

    #[tokio::test]
    async fn i11657_slow_channel_reads_leave_other_posts_and_thread_ack_responsive() {
        check_cross_channel_delivery(false).await;
    }

    #[tokio::test]
    async fn i11657_rate_limited_requests_leave_other_posts_and_thread_ack_responsive() {
        check_cross_channel_delivery(true).await;
    }

    async fn check_cross_channel_delivery(limited: bool) {
        use crate::services::discord::test_fixtures::discord_http as fake;
        use adk_discord::services::discord::{http, session_runtime::checked_thread_parent};
        use adk_runtime::services::tui_o::repost::{io::send_limited, send::AttemptGuard};
        use axum::response::IntoResponse;
        use poise::serenity_prelude::{
            HttpBuilder, InteractionId,
            http::{LightMethod, Request, Route},
        };
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering::SeqCst},
        };
        use tokio::time::timeout;

        let logs = tempfile::NamedTempFile::new().unwrap();
        crate::logging::test_capture::pin_callsite_interest();
        let _logging = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_max_level(tracing::Level::WARN)
                .with_writer(Arc::new(logs.reopen().unwrap()))
                .finish(),
        );
        let (seen, mut arrivals) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let counts = Arc::new([const { AtomicUsize::new(0) }; 3]);
        let (gate, calls) = (release.clone(), counts.clone());
        let router = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let (gate, calls, seen) = (gate.clone(), calls.clone(), seen.clone());
            async move {
                let value = match uri.path() {
                    "/channels/22/messages" => {
                        calls[0].fetch_add(1, SeqCst);
                        seen.send(()).unwrap();
                        gate.acquire().await.unwrap().forget();
                        json!([])
                    }
                    "/api/v10/channels/22" => {
                        if calls[0].fetch_add(1, SeqCst) == 0 {
                            return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "0.1")]).into_response();
                        }
                        let headers = [
                            ("x-ratelimit-limit", "1"),
                            ("x-ratelimit-remaining", "0"),
                            ("x-ratelimit-reset-after", "30"),
                        ];
                        return (headers, Json(json!({}))).into_response();
                    }
                    "/api/v10/channels/33" => json!({"id":"33","type":11,"name":"thread","parent_id":"44","guild_id":"7","position":0,"permission_overwrites":[]}),
                    "/api/v10/channels/55/messages" => {
                        calls[1].fetch_add(1, SeqCst);
                        fake::message_json(1, 55, 2, "ok", "2026-12-26T14:00:00Z")
                    }
                    path if path.ends_with("/callback") => {
                        calls[2].fetch_add(1, SeqCst);
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    _ => return StatusCode::NOT_FOUND.into_response(),
                };
                Json(value).into_response()
            }
        });
        let (base, server) = fake::serve_recording_rest(router).await;
        let bots = ["claude", "codex", "agy"].map(|bot| {
            Arc::new(
                HttpBuilder::new(bot)
                    .proxy(&base)
                    .ratelimiter_disabled(true)
                    .build(),
            )
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .resolve("discord.com", "127.0.0.1:1".parse().unwrap())
            .build()
            .unwrap();
        let http = Arc::new(
            HttpBuilder::new("limited")
                .client(client.clone())
                .proxy(&base)
                .build(),
        );
        let channel_id = ChannelId::new(22);
        let budget = Duration::from_secs(2);
        if limited {
            let req = Request::new(Route::Channel { channel_id }, LightMethod::Get);
            let build = || {
                client
                    .get(format!("{base}/api/v10/channels/22"))
                    .build()
                    .map_err(|e| e.to_string())
            };
            let guard = AttemptGuard::until(None);
            let prime = send_limited((&http, &client), &req, build, &guard, None);
            assert_eq!(
                timeout(budget, prime).await.unwrap().unwrap().status(),
                StatusCode::OK
            );
        }
        let mut pending = tokio::task::JoinSet::new();
        for _ in 0..10 {
            let (base, http) = (base.clone(), http.clone());
            pending.spawn(async move {
                if limited {
                    checked_thread_parent(&http, channel_id).await.unwrap();
                } else {
                    assert_eq!(read_status(&base, 22, 4900).await, None);
                }
            });
        }
        if !limited {
            for _ in 0..8 {
                timeout(budget, arrivals.recv()).await.unwrap().unwrap();
            }
        }
        assert!(
            timeout(Duration::from_millis(1100), pending.join_next())
                .await
                .is_err()
        );
        let posts = bots.iter().map(|bot| async {
            http::send_channel_message(bot, ChannelId::new(55), "ok")
                .await
                .unwrap()
        });
        let slash = async {
            let parent = checked_thread_parent(&bots[0], ChannelId::new(33))
                .await
                .unwrap();
            assert_eq!(parent, Some(ChannelId::new(44)));
            bots[0]
                .create_interaction_response(
                    InteractionId::new(2),
                    "test",
                    &json!({"type":5}),
                    vec![],
                )
                .await
                .unwrap();
        };
        let sent = timeout(
            budget,
            futures::future::join(futures::future::join_all(posts), slash),
        )
        .await;
        assert!(pending.try_join_next().is_none());
        assert!(sent.is_ok(), "cross-channel delivery exceeded 2s");
        if !limited {
            assert_eq!(counts[0].load(SeqCst), 8);
            release.add_permits(10);
            timeout(budget, pending.join_all()).await.unwrap();
            let log = std::fs::read_to_string(logs.path()).unwrap();
            let waits = log
                .lines()
                .filter(|line| line.contains("kind=read"))
                .filter_map(|line| {
                    line.split_once("wait_ms=")?
                        .1
                        .split_whitespace()
                        .next()?
                        .parse::<u64>()
                        .ok()
                });
            assert!(waits.filter(|ms| *ms > 1000).count() >= 2, "{log}");
        }
        assert_eq!(
            counts.each_ref().map(|n| n.load(SeqCst)),
            [if limited { 2 } else { 10 }, 3, 1]
        );
        server.abort();
    }

    #[tokio::test]
    async fn discord_override_keeps_channel_reads_off_proxies_and_redirects() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        if std::env::var_os("FAKE_DISCORD_READ_CHILD").is_some() {
            let base = discord_api_base_url();
            for id in [11, 22] {
                assert!(read_status(&base, id, 3000).await.is_some());
            }
            return;
        }
        let trap = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("http://{}", trap.local_addr().unwrap());
        let escaped = Arc::new(AtomicBool::new(false));
        let hit = escaped.clone();
        let sink = axum::Router::new().fallback(move || async move {
            hit.store(true, Ordering::SeqCst);
            StatusCode::FORBIDDEN
        });
        tokio::spawn(axum::serve(trap, sink).into_future());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/v10", listener.local_addr().unwrap());
        let location = target.clone();
        let api = axum::Router::new()
            .fallback(move || async move { (StatusCode::FOUND, [("location", location)]) });
        tokio::spawn(axum::serve(listener, api).into_future());
        let mut leaks = Vec::new();
        for proxy in [false, true] {
            escaped.store(false, Ordering::SeqCst);
            let mut cmd = tokio::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "discord_override_keeps_channel_reads_off_proxies_and_redirects",
                "--test-threads=1",
            ])
            .env_clear()
            .env("FAKE_DISCORD_READ_CHILD", "1")
            .env("AGENTDESK_DISCORD_API_BASE_URL", &base);
            if proxy {
                cmd.env("HTTP_PROXY", &target);
            }
            let output = cmd.output().await.unwrap();
            assert!(output.status.success(), "{output:?}");
            if escaped.load(Ordering::SeqCst) {
                leaks.push(if proxy { "proxy" } else { "redirect" });
            }
        }
        assert!(leaks.is_empty(), "{leaks:?}");
    }

    #[tokio::test]
    async fn channel_messages_allows_only_configured_unbound_channels() {
        use crate::test_support::wait::{WAIT_CAP, await_within};

        const WITH_ATTACHMENT: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\n\r\n[{\"id\":\"1\",\"attachments\":[{\"id\":\"2\",\"filename\":\"gallery.png\"}]}]";
        let base = await_within(
            serve_routes(&[
                ("/channels/123", 0, PLAIN),
                ("/channels/456", 0, PLAIN),
                ("/channels/123/messages", 0, WITH_ATTACHMENT),
                ("/channels/456/messages", 0, WITH_ATTACHMENT),
            ]),
            WAIT_CAP,
        )
        .await;
        let read = DiscordRead {
            api_base: &base,
            deadline: Duration::from_secs(5),
            token: || Some("token".to_string()),
            mapped: |_, _| false,
        };
        let config: crate::config::DiscordConfig =
            serde_yaml::from_str("message_read_channel_ids: [123]").unwrap();
        let query = MessagesQuery {
            limit: None,
            before: None,
            after: None,
        };
        let request = |id| {
            await_within(
                read_channel_messages(
                    &read,
                    ChannelId::new(id),
                    &query,
                    &config.message_read_channel_ids,
                ),
                WAIT_CAP,
            )
        };

        let error = request(456).await.unwrap_err();
        assert_eq!(error.status(), StatusCode::FORBIDDEN);
        assert_eq!(error.message(), "channel not in role-map");

        let (status, Json(body)) = request(123)
            .await
            .expect("the configured unbound channel should return 200");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"messages": [{"id": "1", "attachments": [{"id": "2", "filename": "gallery.png"}]}]})
        );
    }

    #[tokio::test]
    async fn channel_messages_read_ends_within_one_deadline_across_role_lookups() {
        let timed_out = Some((StatusCode::GATEWAY_TIMEOUT, ErrorCode::Discord));
        let cases: [(&'static [Route], u64, u64, Option<(StatusCode, ErrorCode)>); 9] = [
            (&[("/channels/11", 0, STALL)], 11, 300, timed_out),
            (&[("/channels/11", 0, PARTIAL)], 11, 300, timed_out),
            (
                &[("/channels/11", 0, THREAD), ("/channels/22", 0, STALL)],
                11,
                300,
                timed_out,
            ),
            (
                &[("/channels/11", 0, THREAD), ("/channels/22", 0, PARTIAL)],
                11,
                300,
                timed_out,
            ),
            (&[("/channels/22/messages", 0, STALL)], 22, 300, timed_out),
            (&[("/channels/22/messages", 0, PARTIAL)], 22, 300, timed_out),
            (
                &[
                    ("/channels/11", 250, THREAD),
                    ("/channels/22", 250, PLAIN),
                    ("/channels/11/messages", 250, MSGS),
                ],
                11,
                600,
                timed_out,
            ),
            (
                &[
                    ("/channels/11", 250, THREAD),
                    ("/channels/22", 250, PLAIN),
                    ("/channels/11/messages", 250, MSGS),
                ],
                11,
                3000,
                None,
            ),
            (
                &[("/channels/11", 0, PLAIN)],
                11,
                300,
                Some((StatusCode::FORBIDDEN, ErrorCode::Discord)),
            ),
        ];
        for (index, (routes, channel, deadline_ms, want)) in cases.into_iter().enumerate() {
            let base = serve_routes(routes).await;
            assert_eq!(
                read_status(&base, channel, deadline_ms).await,
                want,
                "case {index}"
            );
        }
        let dropped = read_status(&serve_routes(&[]).await, 22, u64::MAX).await;
        assert_eq!(dropped, Some((StatusCode::BAD_GATEWAY, ErrorCode::Discord)));
    }
    #[tokio::test]
    async fn channel_messages_outcome_keeps_rate_limit_status_for_non_json_body() {
        let response = stub_upstream(
            b"HTTP/1.1 429 Too Many Requests\r\nContent-Type: text/html\r\n\
Retry-After: 2\r\nConnection: close\r\n\r\n<html>error 1015</html>",
        )
        .await;

        let error = channel_messages_outcome(7, response)
            .await
            .expect_err("a rate-limited upstream is not a success");

        assert_eq!(error.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(error.context().get("upstream_status"), Some(&json!(429)));
        assert_eq!(error.context().get("retry_after"), Some(&json!(2.0)));
    }

    #[test]
    fn channel_messages_response_normalizes_http_date_retry_after() {
        let retry_after = |header: Option<&str>, body| {
            let error =
                interpret_channel_messages_response(StatusCode::TOO_MANY_REQUESTS, header, body)
                    .expect_err("429 must not be wrapped as a 200 message list");
            assert_eq!(error.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(error.context().get("upstream_status"), Some(&json!(429)));
            error
                .context()
                .get("retry_after")
                .and_then(Value::as_f64)
                .expect("numeric retry_after")
        };
        let at = chrono::Utc::now() + chrono::Duration::seconds(30);
        let header = at.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        let seconds = retry_after(Some(&header), Some(json!({"retry_after": 1.5})));
        assert!(
            (28.0..=30.0).contains(&seconds),
            "unexpected delay {seconds}"
        );
        for (header, body, expected) in [
            (Some("Sun, 09 Sep 2001 01:46:40 GMT"), None, 0.0),
            (Some("soon"), Some(json!({"retry_after": "1.5"})), 1.5),
            (Some("3"), Some(json!({"retry_after": 1.5})), 3.0),
            (None, Some(json!({"retry_after": 1.5})), 1.5),
        ] {
            assert_eq!(retry_after(header, body), expected, "{header:?}");
        }
    }

    #[test]
    fn channel_messages_response_rejects_non_array_success_body() {
        let error = interpret_channel_messages_response(
            StatusCode::OK,
            None,
            Some(json!({"messages": []})),
        )
        .expect_err("an object body is not a message list");

        assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(error.context().get("upstream_status"), Some(&json!(200)));
    }
}
