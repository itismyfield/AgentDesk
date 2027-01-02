use futures::future::BoxFuture;
use std::future::Future;
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

use crate::domain::outbound::{DeliveryResult, OutboundDelivery, OutboundIntent};

pub mod rest_admission;

pub use rest_admission::within;

pub fn admitted<F: Future>(request: F) -> impl Future<Output = F::Output> {
    rest_admission::admitted(std::any::type_name::<F>(), request)
}

#[derive(Default)]
pub struct GuildChannelAccess {
    pub id: u64,
    pub name: String,
    pub parent_id: Option<u64>,
    pub text: bool,
    pub category: bool,
    pub use_allowed: bool,
    pub create_allowed: bool,
}

type GuildChannels = for<'a> fn(
    u64,
    &'a str,
    &'a [Option<&'a str>],
    Option<&'a str>,
    &'a str,
) -> BoxFuture<'a, Result<(Vec<GuildChannelAccess>, bool), String>>;

pub async fn guild_channel_access(
    id: u64,
    command: &str,
    tokens: &[Option<&str>],
    notify: Option<&str>,
    denied: &str,
) -> Result<(Vec<GuildChannelAccess>, bool), String> {
    let port = PORT.get().ok_or("discord http outbound not installed")?;
    (port.guild_channels)(id, command, tokens, notify, denied).await
}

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

pub fn discord_proxy_origin() -> Result<Option<String>, &'static str> {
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

pub fn discord_proxy() -> Option<String> {
    discord_proxy_origin().expect("invalid Discord API override")
}

pub fn validate_discord_api_base_override() {
    if let Err(reason) = discord_proxy_origin() {
        eprintln!("{OVERRIDE} rejected: {reason}");
        std::process::exit(1);
    }
}

pub fn discord_api_base_url() -> String {
    match discord_proxy() {
        Some(origin) => format!("{origin}/api/v10"),
        None => DISCORD_API_BASE.to_owned(),
    }
}

pub fn build_discord_reqwest_client() -> reqwest::Client {
    static DIRECT: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(REQUEST_LIMIT)
            .build()
            .expect("Discord HTTP client")
    });
    static PROXY: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(REQUEST_LIMIT)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("Discord HTTP client")
    });
    if discord_proxy().is_some() {
        PROXY.clone()
    } else {
        DIRECT.clone()
    }
}

pub fn build_discord_no_redirect_reqwest_client() -> reqwest::Client {
    static DIRECT: LazyLock<reqwest::Client> = LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(REQUEST_LIMIT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("Discord HTTP client")
    });
    if discord_proxy().is_some() {
        build_discord_reqwest_client()
    } else {
        DIRECT.clone()
    }
}

pub fn validated_gateway_url(value: &str) -> Result<String, &'static str> {
    let origin = loopback(value, "ws://", "gateway")?;
    let path = value["ws://".len()..]
        .split_once('/')
        .map_or("", |(_, path)| path);
    Ok(format!("{origin}/{path}"))
}

#[cfg(all(debug_assertions, target_os = "linux"))]
pub async fn verify_proxy_gateway(rejected: &'static str) -> Result<(), &'static str> {
    let origin = discord_proxy_origin()?.ok_or(rejected)?;
    let reply = build_discord_reqwest_client()
        .get(format!("{origin}/api/v10/gateway"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .map_err(|_| rejected)?;
    if !reply.status().is_success() {
        return Err(rejected);
    }
    let data: serde_json::Value = reply.json().await.map_err(|_| rejected)?;
    let gateway = validated_gateway_url(data["url"].as_str().ok_or(rejected)?)?;
    let authority = origin.strip_prefix("http://").ok_or(rejected)?;
    if gateway != format!("ws://{authority}/gateway") {
        return Err(rejected);
    }
    Ok(())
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

struct HttpOutboundPort {
    deliver: Deliver,
    guild_channels: GuildChannels,
}

static PORT: OnceLock<HttpOutboundPort> = OnceLock::new();

pub fn install(deliver: Deliver, guild_channels: GuildChannels) {
    let _ = PORT.set(HttpOutboundPort {
        deliver,
        guild_channels,
    });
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
}

impl OutboundDelivery for HttpOutbound {
    fn deliver(&self, intent: OutboundIntent) -> BoxFuture<'_, DeliveryResult> {
        match PORT.get() {
            Some(port) => (port.deliver)(self.clone(), intent),
            None => Box::pin(std::future::ready(DeliveryResult::PermanentFailure {
                reason: "discord http outbound not installed".to_string(),
                unsent: true,
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test(flavor = "current_thread")]
    async fn discord_reqwest_client_reuses_connection_pool_across_calls() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_server = Arc::clone(&accepted);
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                accepted_server.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 1024];
                    loop {
                        let n = match stream.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        req.extend_from_slice(&buf[..n]);
                        while let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            req.drain(..pos + 4);
                            let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok";
                            if stream.write_all(reply).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });

        let build_started = std::time::Instant::now();
        for _ in 0..100 {
            let _ = build_discord_reqwest_client();
        }
        let build_100_us = build_started.elapsed().as_micros();

        let url = format!("http://{addr}/ping");
        for _ in 0..10 {
            let body = build_discord_reqwest_client()
                .get(&url)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert_eq!(body, "ok");
        }
        server.abort();

        let conns = accepted.load(Ordering::SeqCst);
        eprintln!(
            "MEASURED[discord_http] accepted_connections={conns}/10 build_100_us={build_100_us}"
        );
        assert_eq!(
            conns, 1,
            "discord reqwest client did not reuse connection pool: accepted_connections={conns}/10 build_100_us={build_100_us}"
        );
        panic!(
            "AFTER_MEASURED[discord_http] accepted_connections={conns}/10 build_100_us={build_100_us}"
        );
    }
}
