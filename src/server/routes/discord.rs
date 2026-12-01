use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use poise::serenity_prelude::ChannelId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

use super::AppState;
use crate::db::agents::load_all_agent_channel_bindings_pg;
use crate::error::{AppError, AppResult, ErrorCode};

// ── Handlers ───────────────────────────────────────────────────

/// GET /api/discord/bindings
///
/// Reads agent channel bindings from Postgres.
pub async fn list_bindings(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if let Some(pool) = state.pg_pool_ref() {
        return list_bindings_pg(pool).await;
    }

    Ok((StatusCode::OK, Json(json!({"bindings": []}))))
}

async fn list_bindings_pg(pool: &sqlx::PgPool) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let map = match load_all_agent_channel_bindings_pg(pool).await {
        Ok(m) => m,
        Err(error) => {
            return Err(AppError::internal(format!("pg query failed: {error}")));
        }
    };

    let bindings: Vec<serde_json::Value> = map
        .into_iter()
        .filter(|(_, b)| {
            b.discord_channel_id.is_some()
                || b.discord_channel_alt.is_some()
                || b.discord_channel_cc.is_some()
                || b.discord_channel_cdx.is_some()
        })
        .map(|(agent_id, b)| {
            json!({
                "agentId": agent_id,
                "channelId": b.primary_channel(),
                "counterModelChannelId": b.counter_model_channel(),
                "provider": b.provider,
                "discord_channel_id": b.discord_channel_id,
                "discord_channel_alt": b.discord_channel_alt,
                "discord_channel_cc": b.discord_channel_cc,
                "discord_channel_cdx": b.discord_channel_cdx,
                "source": "config",
            })
        })
        .collect();

    Ok((StatusCode::OK, Json(json!({"bindings": bindings}))))
}

// ── Discord proxy APIs ──────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct MessagesQuery {
    pub limit: Option<u32>,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Parse a channel id string into a `ChannelId`. Returns 400 if it isn't a
/// valid u64.
macro_rules! __adk_probe_item_75_1 {
    ($__vis0:vis) => {
$__vis0 fn parse_channel_id(raw: &str) -> AppResult<ChannelId> {
    raw.parse::<u64>()
        .map(ChannelId::new)
        .map_err(|_| AppError::bad_request("invalid channel id"))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_75_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_75_1!(pub);

/// Issue #2047 Finding 5 — confused-deputy fix. The proxy uses the announce
/// bot token which is a member of *many* channels. Without an authorisation
/// check the dashboard would happily read any channel the bot can see. Limit
/// the proxy to channels that are registered in the agentdesk role-map.
///
/// We accept any binding the resolver returns (`agentdesk_config`,
/// or `org_schema`) — the goal is "is this channel known to
/// the operator?" not "which agent owns it?". Threads inherit the parent's
/// binding via the resolver's parent walk where applicable.
async fn ensure_channel_is_role_mapped(
    read: &DiscordRead<'_>,
    channel_id: ChannelId,
) -> AppResult<()> {
    // First pass: try without a channel name (fast path for `byChannelId`
    // entries). `byChannelName` fallback requires the channel name so we
    // fetch it from Discord when the cheap lookup misses — same trade-off as
    // the `/api/discord/send` handler.
    if (read.mapped)(channel_id, None) {
        return Ok(());
    }

    let token = match (read.token)() {
        Some(token) => token,
        None => {
            // Without a bot token we can't fetch the channel name; behave as
            // a hard deny rather than open the proxy by accident.
            return Err(AppError::new(
                StatusCode::FORBIDDEN,
                ErrorCode::Discord,
                "channel not in role-map",
            ));
        }
    };

    let client = reqwest::Client::new();
    let channel_info = fetch_discord_channel_info(&client, read.api_base, &token, channel_id).await;
    let channel_name = channel_info.as_ref().and_then(discord_channel_name);

    if (read.mapped)(channel_id, channel_name.as_deref()) {
        return Ok(());
    }

    if let Some(parent_id) = channel_info.as_ref().and_then(thread_parent_id) {
        // The JSON parent only picks the checked read that records an O thread target.
        let recorded = crate::services::tui_o::cutover::record_thread_child_by_id(
            channel_id.get(),
            parent_id.get(),
        );
        if let Err(detail) = recorded.await {
            tracing::warn!(
                channel = channel_id.get(),
                detail,
                "[tui_o] API thread parent not recorded"
            );
        }
        let parent_info =
            fetch_discord_channel_info(&client, read.api_base, &token, parent_id).await;
        let parent_name = parent_info.as_ref().and_then(discord_channel_name);
        if (read.mapped)(parent_id, parent_name.as_deref()) {
            return Ok(());
        }
    };

    Err(AppError::new(
        StatusCode::FORBIDDEN,
        ErrorCode::Discord,
        "channel not in role-map",
    ))
}

async fn fetch_discord_channel_info(
    client: &reqwest::Client,
    api_base: &str,
    token: &str,
    channel_id: ChannelId,
) -> Option<Value> {
    let url = format!("{api_base}/channels/{}", channel_id.get());
    client
        .get(&url)
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
        .ok()
        .filter(|resp| resp.status().is_success())?
        .json::<Value>()
        .await
        .ok()
}

fn discord_channel_name(payload: &Value) -> Option<String> {
    payload
        .get("name")
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

macro_rules! __adk_probe_item_177_1 {
    ($__vis0:vis) => {
$__vis0 fn thread_parent_id(payload: &Value) -> Option<ChannelId> {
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
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_177_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_177_1!(pub);

/// GET /api/discord/channels/:id/messages
///
/// Proxy to Discord REST API — read recent messages from a channel or thread.
pub async fn channel_messages(
    Path(channel_id_raw): Path<String>,
    Query(params): Query<MessagesQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let channel_id = parse_channel_id(&channel_id_raw)?;
    let messages = read_channel_messages(&DiscordRead::LIVE, channel_id, &params).await?;
    Ok((StatusCode::OK, Json(json!({"messages": messages}))))
}

/// Discord endpoint, read deadline and role-map lookups; tests point them at a stub upstream.
macro_rules! __adk_probe_item_206_1 {
    ($__vis0:vis) => {
$__vis0 struct DiscordRead<'a> {
    api_base: &'a str,
    deadline: Duration,
    token: fn() -> Option<String>,
    mapped: fn(ChannelId, Option<&str>) -> bool,
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_206_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_206_1!(pub);

impl DiscordRead<'static> {
    /// A stalled Discord used to hold the caller forever; a whole read now ends within 10 s.
    const LIVE: Self = Self {
        api_base: "https://discord.com/api/v10",
        deadline: Duration::from_secs(10),
        token: live_announce_token,
        mapped: live_role_mapped,
    };
}

fn live_announce_token() -> Option<String> {
    crate::credential::read_bot_token(crate::domain::bot_role::UtilityBotRole::Announce.alias())
}

fn live_role_mapped(channel_id: ChannelId, channel_name: Option<&str>) -> bool {
    crate::services::discord::resolve_channel_role_binding(channel_id, channel_name).is_some()
}

/// One deadline spans the role-map lookups and the message read, so no stage restarts the clock.
macro_rules! __adk_probe_item_232_1 {
    ($__vis0:vis) => {
$__vis0 async fn read_channel_messages(
    read: &DiscordRead<'_>,
    channel_id: ChannelId,
    params: &MessagesQuery,
) -> AppResult<Value> {
    let work = async {
        ensure_channel_is_role_mapped(read, channel_id).await?;

        let Some(token) = (read.token)() else {
            return Err(
                AppError::internal("announce bot token not found").with_code(ErrorCode::Discord)
            );
        };

        let limit = params.limit.unwrap_or(10).min(100);

        // Issue #2047 Finding 12 — build the query with `Client::query` so values
        // are URL-encoded and cannot inject extra parameters.
        let mut query_params: Vec<(&str, String)> = vec![("limit", limit.to_string())];
        if let Some(before) = params.before.as_ref().and_then(snowflake_or_none) {
            query_params.push(("before", before));
        }
        if let Some(after) = params.after.as_ref().and_then(snowflake_or_none) {
            query_params.push(("after", after));
        }

        let url = format!("{}/channels/{}/messages", read.api_base, channel_id.get());

        // #2723 diagnostic: log the query we forward to Discord so the
        // driver-side timeout symptom can be correlated with the upstream
        // request. Logged at info because this is an E2E investigation
        // and we want it visible in the default rolling log.
        tracing::info!(
            channel_id = channel_id.get(),
            limit,
            before = params.before.as_deref().unwrap_or(""),
            after = params.after.as_deref().unwrap_or(""),
            "[#2723] channel_messages → upstream"
        );

        fetch_channel_messages(channel_id.get(), &url, &token, &query_params).await
    };
    tokio::time::timeout(read.deadline, work)
        .await
        .unwrap_or_else(|_| Err(channel_messages_timed_out(channel_id.get())))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_232_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_232_1!(pub);

async fn fetch_channel_messages(
    channel_id: u64,
    url: &str,
    token: &str,
    query_params: &[(&str, String)],
) -> AppResult<Value> {
    let response = match reqwest::Client::new()
        .get(url)
        .header("Authorization", format!("Bot {token}"))
        .query(query_params)
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(error) => {
            tracing::warn!(
                channel_id,
                error = %error,
                "[#2723] channel_messages discord request failed"
            );
            return Err(AppError::new(
                StatusCode::BAD_GATEWAY,
                ErrorCode::Discord,
                "discord request failed",
            ));
        }
    };
    channel_messages_outcome(channel_id, response).await
}

fn channel_messages_timed_out(channel_id: u64) -> AppError {
    tracing::warn!(channel_id, "channel_messages discord request timed out");
    AppError::new(
        StatusCode::GATEWAY_TIMEOUT,
        ErrorCode::Discord,
        "discord request timed out",
    )
}

/// Decode the upstream response and interpret it (#5702, #5787).
///
/// Split out of the handler so a stub upstream can exercise the real
/// `reqwest` decode path: the status and its retry hint have to survive a body
/// that is not JSON at all, which is what Cloudflare serves for an edge 429.
macro_rules! __adk_probe_item_323_1 {
    ($__vis0:vis) => {
$__vis0 async fn channel_messages_outcome(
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
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_323_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_323_1!(pub);

/// Interpret the upstream `GET /channels/{id}/messages` response (#5702).
///
/// The route used to answer `200 {"messages": <body>}` whatever the upstream
/// status was, so a Discord `429 {"retry_after": ...}` object reached callers
/// as a successful, empty-looking message list. Non-2xx statuses now propagate
/// with their retry hint even when the body never decoded as JSON (`body` is
/// `None`, #5787), and a success must carry a JSON array.
macro_rules! __adk_probe_item_376_1 {
    ($__vis0:vis) => {
$__vis0 fn interpret_channel_messages_response(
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
        let mut error = AppError::new(
            status,
            ErrorCode::Discord,
            format!("discord upstream returned {}", upstream_status.as_u16()),
        )
        .with_context("upstream_status", upstream_status.as_u16());
        if let Some(retry_hint) = retry_hint {
            error = error.with_context("retry_after", retry_hint);
        }
        return Err(error);
    }

    let Some(body) = body else {
        return Err(AppError::new(
            StatusCode::BAD_GATEWAY,
            ErrorCode::Discord,
            "discord response decode failed",
        ));
    };

    if !body.is_array() {
        return Err(AppError::new(
            StatusCode::BAD_GATEWAY,
            ErrorCode::Discord,
            "discord returned a non-array message list",
        )
        .with_context("upstream_status", upstream_status.as_u16()));
    }

    Ok(body)
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_376_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_376_1!(pub);

/// Normalize a `Retry-After` header to seconds (#5787).
///
/// RFC 9110 allows delta-seconds or an HTTP-date; the E2E harness only knows
/// how to wait on a number, so a date becomes the seconds left until it (never
/// negative) and an unparsable value is dropped so the body hint can be used.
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

/// Normalize a JSON body `retry_after` (number or string) to seconds (#5787).
fn json_retry_after_seconds(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0),
        Value::String(raw) => retry_after_seconds(raw),
        _ => None,
    }
}

/// Snowflake validator — Discord IDs are decimal u64. Anything else is
/// dropped so a caller cannot smuggle extra `&key=value` segments through the
/// `before` / `after` parameters.
macro_rules! __adk_probe_item_458_1 {
    ($__vis0:vis) => {
$__vis0 fn snowflake_or_none(value: &String) -> Option<String> {
    let trimmed = value.trim();
    if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
        Some(trimmed.to_string())
    } else {
        None
    }
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_458_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_458_1!(pub);

/// GET /api/discord/channels/:id
///
/// Proxy to Discord REST API — get channel/thread info.
pub async fn channel_info(
    Path(channel_id_raw): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let channel_id = parse_channel_id(&channel_id_raw)?;
    ensure_channel_is_role_mapped(&DiscordRead::LIVE, channel_id).await?;

    let token = match crate::credential::read_bot_token(
        crate::domain::bot_role::UtilityBotRole::Announce.alias(),
    ) {
        Some(t) => t,
        None => {
            return Err(
                AppError::internal("announce bot token not found").with_code(ErrorCode::Discord)
            );
        }
    };

    let url = format!("https://discord.com/api/v10/channels/{}", channel_id.get());
    match reqwest::Client::new()
        .get(&url)
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
    {
        Ok(resp) => match resp.json::<serde_json::Value>().await {
            Ok(data) => Ok((StatusCode::OK, Json(data))),
            Err(_) => Err(AppError::new(
                StatusCode::BAD_GATEWAY,
                ErrorCode::Discord,
                "discord response decode failed",
            )),
        },
        Err(_) => Err(AppError::new(
            StatusCode::BAD_GATEWAY,
            ErrorCode::Discord,
            "discord request failed",
        )),
    }
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", macro_export)]
macro_rules! __adk_upper_server_routes_discord_tests {
    () => {
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snowflake_or_none_accepts_digits_only() {
        assert_eq!(
            snowflake_or_none(&"1234567890".to_string()),
            Some("1234567890".to_string())
        );
        assert_eq!(
            snowflake_or_none(&"  555  ".to_string()),
            Some("555".to_string())
        );
    }

    #[test]
    fn snowflake_or_none_rejects_injection_attempts() {
        assert_eq!(snowflake_or_none(&"123&malicious=1".to_string()), None);
        assert_eq!(snowflake_or_none(&"12 OR 1=1".to_string()), None);
        assert_eq!(snowflake_or_none(&"123abc".to_string()), None);
        assert_eq!(snowflake_or_none(&"".to_string()), None);
    }

    /// Serve one canned HTTP response so a test can drive the real `reqwest`
    /// decode path instead of handing the helper a ready-made `Value`.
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

    /// Answer each request by exact path after its delay, keeping the socket open like a stalled upstream.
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

    /// Read channel 11 (a thread under mapped parent 22) or 22 itself; the outer bound fails a deadline that never fires.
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
        let outcome = read_channel_messages(&read, ChannelId::new(channel), &query);
        let outcome = tokio::time::timeout(Duration::from_secs(5), outcome).await;
        outcome
            .expect("the read deadline must end the request")
            .err()
            .map(|e| (e.status(), e.code()))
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
            // Each stage fits the deadline alone; together they overrun it.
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
        // A dropped connection stays a plain transport failure. No deadline races it:
        // Windows retries a refused loopback connect for seconds, past any short deadline.
        let dropped = read_status(&serve_routes(&[]).await, 22, u64::MAX).await;
        assert_eq!(dropped, Some((StatusCode::BAD_GATEWAY, ErrorCode::Discord)));
    }
    #[tokio::test]
    async fn channel_messages_outcome_keeps_rate_limit_status_for_non_json_body() {
        // Cloudflare answers an edge 429 with an HTML page, so the decode fails
        // after the status and Retry-After are already in hand (#5787).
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

    #[tokio::test]
    async fn channel_messages_outcome_rejects_non_json_success_body() {
        let response = stub_upstream(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<html>ok</html>",
        )
        .await;

        let error = channel_messages_outcome(7, response)
            .await
            .expect_err("a success body that is not JSON is not a message list");

        assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(error.message(), "discord response decode failed");
    }

    #[test]
    fn channel_messages_response_normalizes_http_date_retry_after() {
        // The harness waits on a number, so an HTTP-date header has to reach
        // `context.retry_after` as seconds rather than as a date string (#5787).
        let at = chrono::Utc::now() + chrono::Duration::seconds(30);
        let header = at.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        let dated = interpret_channel_messages_response(
            StatusCode::TOO_MANY_REQUESTS,
            Some(&header),
            Some(json!({"retry_after": 1.5})),
        )
        .expect_err("429 must not be wrapped as a 200 message list");
        let seconds = dated
            .context()
            .get("retry_after")
            .and_then(Value::as_f64)
            .expect("an HTTP-date Retry-After must arrive as seconds");
        assert!(
            (28.0..=30.0).contains(&seconds),
            "unexpected delay {seconds}"
        );

        // A date already in the past is a zero wait, never a negative one.
        let past = interpret_channel_messages_response(
            StatusCode::TOO_MANY_REQUESTS,
            Some("Sun, 09 Sep 2001 01:46:40 GMT"),
            None,
        )
        .expect_err("429 must not be wrapped as a 200 message list");
        assert_eq!(past.context().get("retry_after"), Some(&json!(0.0)));

        // An unparsable header is dropped so the body hint still applies, and a
        // string body hint is normalized the same way.
        let unparsable = interpret_channel_messages_response(
            StatusCode::TOO_MANY_REQUESTS,
            Some("soon"),
            Some(json!({"retry_after": "1.5"})),
        )
        .expect_err("429 must not be wrapped as a 200 message list");
        assert_eq!(unparsable.context().get("retry_after"), Some(&json!(1.5)));
    }

    #[test]
    fn channel_messages_response_passes_through_array_bodies() {
        let empty = interpret_channel_messages_response(StatusCode::OK, None, Some(json!([])))
            .expect("an empty array is a valid message list");
        assert_eq!(empty, json!([]));

        let filled =
            interpret_channel_messages_response(StatusCode::OK, None, Some(json!([{"id":"1"}])))
                .expect("a populated array is a valid message list");
        assert_eq!(filled.as_array().map(|a| a.len()), Some(1));
    }

    #[test]
    fn channel_messages_response_propagates_upstream_rate_limit() {
        let body = json!({"message": "You are being rate limited.", "retry_after": 1.5});
        let error = interpret_channel_messages_response(
            StatusCode::TOO_MANY_REQUESTS,
            Some("3"),
            Some(body.clone()),
        )
        .expect_err("429 must not be wrapped as a 200 message list");

        assert_eq!(error.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(error.context().get("upstream_status"), Some(&json!(429)));
        // The header wins over the body hint when both are present.
        assert_eq!(error.context().get("retry_after"), Some(&json!(3.0)));

        // Retry hint falls back to the body when Discord omits the header.
        let from_body =
            interpret_channel_messages_response(StatusCode::TOO_MANY_REQUESTS, None, Some(body))
                .expect_err("429 must not be wrapped as a 200 message list");
        assert_eq!(from_body.context().get("retry_after"), Some(&json!(1.5)));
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

    #[test]
    fn parse_channel_id_validates_u64() {
        // ChannelId::new(0) panics in serenity, so we don't exercise the
        // zero case — Discord never issues 0 snowflakes anyway.
        assert!(parse_channel_id("1234567890").is_ok());
        assert!(parse_channel_id("not-a-number").is_err());
        assert!(parse_channel_id("-1").is_err());
        assert!(parse_channel_id("").is_err());
    }

    #[test]
    fn thread_parent_id_extracts_discord_thread_parent() {
        let payload = json!({
            "id": "222",
            "parent_id": "111",
            "type": 11,
            "name": "thread"
        });

        assert_eq!(thread_parent_id(&payload).map(|id| id.get()), Some(111));
    }

    #[test]
    fn thread_parent_id_ignores_regular_channels() {
        let payload = json!({
            "id": "111",
            "type": 0,
            "name": "parent"
        });

        assert_eq!(thread_parent_id(&payload), None);
    }
}
    };
}
#[cfg(test)]
__adk_upper_server_routes_discord_tests!();
