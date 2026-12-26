use futures::future::BoxFuture;
use poise::serenity_prelude as serenity;
use serenity::{
    ChannelId, MessageFlags,
    http::{ErrorResponse, HttpError, LightMethod, Request, Route},
};
use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

use crate::domain::outbound::port::{DispatchMessagePostError, DispatchMessagePostErrorKind};
use crate::domain::outbound::{DeliveryResult, OutboundDelivery, OutboundIntent};

pub mod raw_message;
pub mod rest_admission;

pub use rest_admission::within;

pub fn admitted<F: Future>(request: F) -> impl Future<Output = F::Output> {
    rest_admission::admitted(std::any::type_name::<F>(), request)
}

pub fn discord_request<'a>(
    http: &'a serenity::Http,
    request: Request<'a>,
    kind: &'static str,
) -> BoxFuture<'a, serenity::Result<reqwest::Response>> {
    static CLIENT: std::sync::LazyLock<reqwest::Client> =
        std::sync::LazyLock::new(build_discord_reqwest_client);
    Box::pin(async move {
        let method = request.method_ref().reqwest_method();
        let target = (http, &*CLIENT, http.proxy.as_deref());
        let retry = http.ratelimiter.is_some();
        let response = rest_admission::execute(target, request, kind, retry).await?;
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
    let request = Request::new(Route::Channel { channel_id }, LightMethod::Get);
    discord_json(http, request, kind)
}

pub async fn typing(http: &serenity::Http, channel_id: ChannelId) -> Result<(), String> {
    let request = Request::new(Route::ChannelTyping { channel_id }, LightMethod::Post);
    discord_request(http, request, "typing")
        .await
        .map(drop)
        .map_err(|error| error.to_string())
}

pub const NO_LINK_PREVIEWS: MessageFlags = MessageFlags::SUPPRESS_EMBEDS;

const DISCORD_API_BASE: &str = "https://discord.com/api/v10";

pub const REQUEST_LIMIT: Duration = Duration::from_secs(60);

const OVERRIDE: &str = "AGENTDESK_DISCORD_API_BASE_URL";

fn loopback(value: &str, scheme: &str, allowed_path: &str) -> Result<String, &'static str> {
    let rest = value.strip_prefix(scheme).ok_or("unexpected scheme")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if !path.is_empty() && path != allowed_path && path.strip_suffix('/') != Some(allowed_path) {
        return Err("unexpected path");
    }
    let (host, port) = authority.rsplit_once(':').ok_or("explicit port required")?;
    let port = port
        .parse::<std::num::NonZeroU16>()
        .ok()
        .filter(|_| port.bytes().all(|b| b.is_ascii_digit()))
        .ok_or("invalid port")?;
    let host = match host {
        "localhost" => "127.0.0.1",
        "[::1]" => host,
        _ if host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback()) =>
        {
            host
        }
        _ => return Err("loopback host without credentials required"),
    };
    Ok(format!("{scheme}{host}:{port}"))
}

fn discord_proxy_origin() -> Result<Option<String>, &'static str> {
    std::env::var_os(OVERRIDE)
        .filter(|raw| !raw.to_string_lossy().trim().is_empty())
        .map(|raw| {
            loopback(
                raw.to_str().ok_or("invalid encoding")?,
                "http://",
                "api/v10",
            )
        })
        .transpose()
}

pub fn validate_discord_api_base_override() {
    if let Err(reason) = discord_proxy_origin() {
        eprintln!("{OVERRIDE} rejected: {reason}");
        std::process::exit(1);
    }
}

pub fn discord_api_base_url() -> String {
    match discord_proxy_origin().expect("invalid Discord API override") {
        Some(origin) => format!("{origin}/api/v10"),
        None => DISCORD_API_BASE.to_owned(),
    }
}

pub fn build_discord_reqwest_client() -> reqwest::Client {
    let builder = reqwest::Client::builder().timeout(REQUEST_LIMIT);
    let builder = if discord_proxy_origin()
        .expect("invalid Discord API override")
        .is_some()
    {
        builder
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
    } else {
        builder
    };
    builder.build().expect("Discord HTTP client")
}

pub fn build_serenity_http(token: &str) -> serenity::http::Http {
    let builder = serenity::http::HttpBuilder::new(token).client(build_discord_reqwest_client());
    match discord_proxy_origin().expect("invalid Discord API override") {
        Some(origin) => builder.proxy(origin).ratelimiter_disabled(true).build(),
        None => builder.build(),
    }
}

pub fn is_loopback_override(http: &serenity::http::Http) -> bool {
    http.ratelimiter.is_none()
        && http.proxy.is_some()
        && discord_proxy_origin().is_ok_and(|origin| origin == http.proxy)
}

pub fn validated_gateway_url(value: &str) -> Result<String, &'static str> {
    let origin = loopback(value, "ws://", "gateway")?;
    let path = value["ws://".len()..]
        .split_once('/')
        .map_or("", |(_, path)| path);
    Ok(format!("{origin}/{path}"))
}

pub fn discord_api_url(base_url: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

#[derive(Clone)]
pub struct HttpOutbound {
    pub client: reqwest::Client,
    pub token: String,
    pub discord_api_base: String,
}

pub(crate) type Deliver = fn(HttpOutbound, OutboundIntent) -> BoxFuture<'static, DeliveryResult>;

pub type Edit = for<'a> fn(
    HttpOutbound,
    &'a str,
    &'a str,
    &'a str,
) -> BoxFuture<'a, Result<String, DispatchMessagePostError>>;

struct HttpOutboundPort {
    deliver: Deliver,
    edit: Edit,
}

static PORT: OnceLock<HttpOutboundPort> = OnceLock::new();

pub fn install(deliver: Deliver, edit: Edit) {
    let _ = PORT.set(HttpOutboundPort { deliver, edit });
}

impl HttpOutbound {
    pub fn new(
        client: reqwest::Client,
        token: impl Into<String>,
        discord_api_base: impl Into<String>,
    ) -> Self {
        Self {
            client,
            token: token.into(),
            discord_api_base: discord_api_base.into(),
        }
    }

    pub async fn edit_message(
        self,
        channel_id: &str,
        message_id: &str,
        content: &str,
    ) -> Result<String, DispatchMessagePostError> {
        let port = PORT.get().ok_or_else(|| {
            DispatchMessagePostError::new(
                DispatchMessagePostErrorKind::Other,
                "discord http outbound not installed".to_string(),
            )
        })?;
        (port.edit)(self, channel_id, message_id, content).await
    }
}

impl OutboundDelivery for HttpOutbound {
    fn deliver(&self, intent: OutboundIntent) -> impl Future<Output = DeliveryResult> + Send {
        async move {
            match PORT.get() {
                Some(port) => (port.deliver)(self.clone(), intent).await,
                None => DeliveryResult::PermanentFailure {
                    reason: "discord http outbound not installed".to_string(),
                },
            }
        }
    }
}
