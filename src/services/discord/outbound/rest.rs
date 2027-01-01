use std::sync::Arc;
use std::time::Duration;

use super::super::ids::sdk_channel;
use crate::domain::ids::ChannelId;
use adk_runtime::services::discord_http::{
    GuildChannelAccess, admitted, build_discord_reqwest_client, discord_proxy,
    discord_proxy_origin, rest_admission::admitted as admitted_as,
};
use futures::future::BoxFuture;
use poise::serenity_prelude as serenity;
use reqwest::StatusCode;
use serenity::http::{ErrorResponse, HttpError, LightMethod, Ratelimit, Request, Route};
use tokio::sync::Mutex;

pub fn discord_request<'a>(
    http: &'a serenity::Http,
    request: Request<'a>,
    kind: &'static str,
) -> BoxFuture<'a, serenity::Result<reqwest::Response>> {
    discord_request_with_retry(http, request, kind, http.ratelimiter.is_some())
}

pub fn discord_request_with_retry<'a>(
    http: &'a serenity::Http,
    request: Request<'a>,
    kind: &'static str,
    retry: bool,
) -> BoxFuture<'a, serenity::Result<reqwest::Response>> {
    static CLIENT: std::sync::LazyLock<reqwest::Client> =
        std::sync::LazyLock::new(build_discord_reqwest_client);
    Box::pin(async move {
        let method = request.method_ref().reqwest_method();
        let target = (http, &*CLIENT, http.proxy.as_deref());
        let response = execute(target, request, kind, retry).await?;
        if response.status().is_success() {
            return Ok(response);
        }
        let error = ErrorResponse::from_response(response, method).await;
        Err(HttpError::UnsuccessfulRequest(error).into())
    })
}

pub fn discord_json<'a, T: serde::de::DeserializeOwned + Send + 'a>(
    http: &'a serenity::Http,
    request: Request<'a>,
    kind: &'static str,
) -> BoxFuture<'a, serenity::Result<T>> {
    Box::pin(async move { Ok(discord_request(http, request, kind).await?.json().await?) })
}

pub fn channel<'a>(
    http: &'a serenity::Http,
    channel_id: ChannelId,
    kind: &'static str,
) -> BoxFuture<'a, serenity::Result<serenity::Channel>> {
    let request = Request::new(
        Route::Channel {
            channel_id: sdk_channel(channel_id),
        },
        LightMethod::Get,
    );
    discord_json(http, request, kind)
}

pub async fn typing(http: &serenity::Http, channel_id: ChannelId) -> Result<(), String> {
    let request = Request::new(
        Route::ChannelTyping {
            channel_id: sdk_channel(channel_id),
        },
        LightMethod::Post,
    );
    discord_request(http, request, "typing")
        .await
        .map(drop)
        .map_err(|error| error.to_string())
}

pub fn guild_channel_access<'a>(
    id: u64,
    command: &'a str,
    tokens: &'a [Option<&'a str>],
    notify: Option<&'a str>,
    denied: &'a str,
) -> BoxFuture<'a, Result<(Vec<GuildChannelAccess>, bool), String>> {
    Box::pin(read_guild_channels(id, command, tokens, notify, denied))
}

async fn read_guild_channels(
    id: u64,
    command: &str,
    tokens: &[Option<&str>],
    notify: Option<&str>,
    denied: &str,
) -> Result<(Vec<GuildChannelAccess>, bool), String> {
    use serenity::{
        ApplicationFlags as Flags, ChannelType, GuildChannel, GuildId, Http, Permissions,
    };
    let id = GuildId::new(id);
    let http = Http::new(command);
    let guild = admitted(http.get_guild(id)).await.map_err(|_| denied)?;
    let channels = admitted(http.get_channels(id)).await.map_err(|_| denied)?;
    let mut members = Vec::new();
    for &token in tokens.iter().flatten() {
        let http = Http::new(token);
        let bot = admitted(http.get_current_user())
            .await
            .map_err(|_| denied)?;
        if token != command && notify != Some(token) {
            let app = admitted(http.get_current_application_info())
                .await
                .map_err(|_| denied)?;
            if !app.flags.is_some_and(|flags| {
                flags.intersects(
                    Flags::GATEWAY_MESSAGE_CONTENT | Flags::GATEWAY_MESSAGE_CONTENT_LIMITED,
                )
            }) {
                return Err("Enable the provider bot Message Content intent and recheck".into());
            }
        }
        members.push(
            admitted(http.get_member(id, bot.id))
                .await
                .map_err(|_| denied)?,
        );
    }
    let permitted = |scope: Option<&GuildChannel>, creating: bool| {
        members.iter().enumerate().all(|(i, member)| {
            let rights = scope.map_or_else(
                || guild.member_permissions(member),
                |c| guild.user_permissions_in(c, member),
            );
            rights.contains(
                Permissions::VIEW_CHANNEL
                    | Permissions::READ_MESSAGE_HISTORY
                    | Permissions::SEND_MESSAGES,
            ) && (i != 0 || !creating || rights.contains(Permissions::MANAGE_CHANNELS))
        })
    };
    let projected = channels
        .iter()
        .map(|channel| GuildChannelAccess {
            id: channel.id.get(),
            name: channel.name.clone(),
            parent_id: channel.parent_id.map(serenity::ChannelId::get),
            text: channel.kind == ChannelType::Text,
            category: channel.kind == ChannelType::Category,
            use_allowed: permitted(Some(channel), false),
            create_allowed: permitted(Some(channel), true),
        })
        .collect();
    Ok((projected, permitted(None, true)))
}

pub fn build_serenity_http(token: &str) -> serenity::http::Http {
    let builder = serenity::http::HttpBuilder::new(token).client(build_discord_reqwest_client());
    match discord_proxy() {
        Some(origin) => builder.proxy(origin).ratelimiter_disabled(true).build(),
        None => builder.build(),
    }
}

pub fn is_loopback_override(http: &serenity::http::Http) -> bool {
    http.ratelimiter.is_none()
        && http.proxy.is_some()
        && discord_proxy_origin().is_ok_and(|origin| origin == http.proxy)
}

fn seconds(response: &reqwest::Response, name: &str) -> Option<Result<Duration, ()>> {
    let value = response.headers().get(name)?.to_str().ok()?;
    let seconds: f64 = value.trim().parse().ok()?;
    let bounded = Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|wait| *wait <= HOOK_LIMIT);
    Some(bounded.ok_or(()))
}

const HOOK_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

pub fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    seconds(response, "retry-after")?.ok()
}

fn hookable(response: &reqwest::Response) -> bool {
    ["retry-after", "x-ratelimit-reset-after"]
        .iter()
        .all(|name| !matches!(seconds(response, name), Some(Err(()))))
}

pub async fn post_hook(
    response: &reqwest::Response,
    bucket: &Mutex<Ratelimit>,
    request: &Request<'_>,
) -> bool {
    if response.status() == StatusCode::TOO_MANY_REQUESTS
        && response.headers().contains_key("x-ratelimit-global")
    {
        let Some(wait) = retry_after(response) else {
            return false;
        };
        tokio::time::sleep(wait).await;
        return true;
    }
    if !hookable(response) {
        return false;
    }
    let mut hook = bucket.lock().await;
    let redo = hook.post_hook(response, request, &|_| {}, false).await;
    matches!(redo, Ok(true))
}

pub async fn bucket(http: &serenity::Http, request: &Request<'_>) -> Arc<Mutex<Ratelimit>> {
    let Some(limiter) = http.ratelimiter.as_ref() else {
        return Arc::default();
    };
    let key = request.route_ref().ratelimiting_bucket();
    Arc::clone(limiter.routes().write().await.entry(key).or_default())
}

pub async fn execute(
    (http, client, base): (&serenity::Http, &reqwest::Client, Option<&str>),
    request: Request<'_>,
    kind: &'static str,
    retry: bool,
) -> serenity::Result<reqwest::Response> {
    let bucket = bucket(http, &request).await;
    loop {
        bucket.lock().await.pre_hook(&request, &|_| {}).await;
        let built = request.clone().build(client, http.token(), base)?;
        let response = admitted_as(kind, async { built.send().await }).await?;
        if (!retry && response.status() == StatusCode::TOO_MANY_REQUESTS)
            || !post_hook(&response, &bucket, &request).await
        {
            return Ok(response);
        }
    }
}
