//! Bounded create-message transport for re-posts: shares the gateway client's route buckets, sends
//! through a client that neither follows redirects nor retries, and repeats only a confirmed 429.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude as serenity;
use reqwest::StatusCode;
use serenity::http::{LightMethod, Multipart, Ratelimit, RatelimitInfo, Request, Route};
use serenity::{ChannelId, MessageId, UserId};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::services::tui_o::repost::send::{
    AttemptGuard, BoundedTransport, CreatedMessage, RepostEnvelope, WireOutcome,
};
use crate::services::tui_o::writer::{PostOutcome, SeenMessage};
use probe::ProbeRead;
use probe::matcher::ObservedMessage;

// The read-only reader, declared beside its reads so it stays dormant with them.
#[path = "../../tui_o/repost/probe.rs"]
pub mod probe;

#[derive(Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// Without the gateway's limiter there are no route buckets to share.
    NoRatelimiter,
    /// Legacy ignores the proxy while a limiter is set, so the two would reach different hosts.
    Proxy,
    Client(String),
}

pub struct RepostHttp {
    http: Arc<serenity::Http>,
    client: reqwest::Client,
    base: Option<String>,
    owner: Option<crate::services::cluster::intake_router_hook::owner_record::output::Scope>,
}

impl RepostHttp {
    /// Uploads one attachment through the route bucket without replaying a request.
    pub async fn post_attachment_once(&self, channel: u64, multipart: Multipart) -> PostOutcome {
        let route = Route::ChannelMessages {
            channel_id: ChannelId::new(channel),
        };
        let request = Request::new(route, LightMethod::Post);
        let response = match self.request_once(route, request, Some(multipart)).await {
            Ok(response) => response,
            Err(error) => return PostOutcome::Uncertain(error),
        };
        match settle(response).await {
            WireOutcome::Created(message) => {
                crate::services::legacy_body_census::transport::record_o_created(
                    channel, message.id, None,
                );
                PostOutcome::Created(SeenMessage {
                    id: message.id,
                    author_id: message.author_id,
                    content: message.content,
                })
            }
            WireOutcome::Refused(status) => PostOutcome::Refused(status),
            WireOutcome::Uncertain(reason) => PostOutcome::Uncertain(reason),
            outcome => PostOutcome::Uncertain(format!("{outcome:?}")),
        }
    }

    pub fn with_owner_scope(
        mut self,
        scope: Option<crate::services::cluster::intake_router_hook::owner_record::output::Scope>,
    ) -> Self {
        self.owner = scope;
        self
    }

    pub fn new(http: Arc<serenity::Http>) -> Result<Self, Unsupported> {
        if http.proxy.is_some() {
            return Err(Unsupported::Proxy);
        }
        Self::build(http, None)
    }

    /// Sends to `base` in place of `https://discord.com`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn at(http: Arc<serenity::Http>, base: String) -> Result<Self, Unsupported> {
        Self::build(http, Some(base))
    }

    /// Keeps the factory's client and rate authority while directing test requests to loopback.
    #[cfg(any(test, feature = "test-support"))]
    pub fn at_base(mut self, base: String) -> Self {
        self.base = Some(base);
        self
    }

    fn build(http: Arc<serenity::Http>, base: Option<String>) -> Result<Self, Unsupported> {
        if http.ratelimiter.is_none() {
            return Err(Unsupported::NoRatelimiter);
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .use_rustls_tls()
            .build()
            .map_err(|error| Unsupported::Client(error.to_string()))?;
        Ok(Self {
            http,
            client,
            base,
            owner: None,
        })
    }
}

fn no_callback(_: RatelimitInfo) {}

fn seconds(response: &reqwest::Response, name: &str) -> Option<Result<Duration, ()>> {
    let value = response.headers().get(name)?.to_str().ok()?;
    let seconds: f64 = value.trim().parse().ok()?;
    // A day is far past any Discord limit; a longer value would overflow the hook's clock math.
    let bounded = Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|wait| *wait <= HOOK_LIMIT);
    Some(bounded.ok_or(()))
}

const HOOK_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    seconds(response, "retry-after")?.ok()
}

/// Serenity's bucket hook panics on a negative or overflowing seconds header, so such a response
/// never reaches it.
fn hookable(response: &reqwest::Response) -> bool {
    ["retry-after", "x-ratelimit-reset-after"]
        .iter()
        .all(|name| !matches!(seconds(response, name), Some(Err(()))))
}

#[derive(serde::Deserialize)]
struct Posted {
    id: MessageId,
    author: Author,
    #[serde(default)]
    content: String,
    #[serde(default)]
    embeds: Vec<Embed>,
}

#[derive(serde::Deserialize)]
struct Author {
    id: UserId,
}

#[derive(serde::Deserialize)]
struct Embed {
    footer: Option<Footer>,
    /// `rich` for a sent embed; Discord's link previews carry another type.
    #[serde(default, rename = "type")]
    kind: Option<String>,
}

#[derive(serde::Deserialize)]
struct Footer {
    text: String,
}

async fn settle(response: reqwest::Response) -> WireOutcome {
    let status = response.status();
    if status.is_success() {
        return match response.json::<Posted>().await {
            Ok(posted) => WireOutcome::Created(CreatedMessage {
                id: posted.id.get(),
                author_id: posted.author.id.get(),
                content: posted.content,
                footers: posted
                    .embeds
                    .into_iter()
                    .filter_map(|embed| Some(embed.footer?.text))
                    .collect(),
            }),
            Err(error) => WireOutcome::Uncertain(format!("unreadable success body: {error}")),
        };
    }
    match status.as_u16() {
        status @ (400 | 403 | 404) => WireOutcome::Refused(status),
        status => WireOutcome::Uncertain(format!("HTTP {status}")),
    }
}

/// After a confirmed 429, waits as Legacy would. `false` means no usable retry time: stop.
async fn wait_out(
    response: &reqwest::Response,
    bucket: &Mutex<Ratelimit>,
    request: &Request<'_>,
) -> bool {
    if response.headers().contains_key("x-ratelimit-global") {
        let Some(wait) = retry_after(response) else {
            return false;
        };
        tokio::time::sleep(wait).await;
        return true;
    }
    if !hookable(response) {
        return false;
    }
    // The bucket hook records the route limit and sleeps out `retry-after` before saying redo.
    let mut hook = bucket.lock().await;
    let redo = hook.post_hook(response, request, &no_callback, false).await;
    matches!(redo, Ok(true))
}

impl BoundedTransport for RepostHttp {
    fn create(
        &self,
        envelope: &RepostEnvelope,
        guard: AttemptGuard,
    ) -> impl Future<Output = WireOutcome> + Send + 'static {
        let (http, client, base) = (
            Arc::clone(&self.http),
            self.client.clone(),
            self.base.clone(),
        );
        let (scope, origin, payload) = (
            self.owner.clone(),
            envelope.output_origin.clone(),
            envelope.payload().to_owned(),
        );
        let channel_id = ChannelId::new(envelope.channel);
        let message = envelope.message();
        let body = serde_json::to_vec(&message);
        async move {
            use crate::services::cluster::intake_router_hook::owner_record::output;
            let hold = match output::acquire(
                scope.as_ref(),
                &channel_id.get().to_string(),
                &payload,
                origin.as_ref(),
            )
            .await
            {
                Ok(hold) => hold,
                Err(error) => {
                    return WireOutcome::Withheld(error.to_string());
                }
            };
            crate::services::legacy_body_census::request_context::census_scope(
                None,
                hold.run(async move {
                    let started_at = chrono::Utc::now().timestamp_millis();
                    let body = match body {
                        Ok(body) => body,
                        Err(error) => {
                            return WireOutcome::Unsent(format!("unencodable message: {error}"));
                        }
                    };
                    let Some(limiter) = http.ratelimiter.as_ref() else {
                        return WireOutcome::Unsent("no shared rate limiter".into());
                    };
                    let route = Route::ChannelMessages { channel_id };
                    let request = Request::new(route, LightMethod::Post).body(Some(body));
                    // Serenity's global 429 lock is private, so only route buckets are shared with Legacy.
                    let bucket = Arc::clone(
                        limiter
                            .routes()
                            .write()
                            .await
                            .entry(route.ratelimiting_bucket())
                            .or_default(),
                    );
                    loop {
                        bucket.lock().await.pre_hook(&request, &no_callback).await;
                        let built =
                            match request
                                .clone()
                                .build(&client, http.token(), base.as_deref())
                            {
                                Ok(builder) => builder.build().map_err(|error| error.to_string()),
                                Err(error) => Err(error.to_string()),
                            };
                        let built = match built {
                            Ok(built) => built,
                            Err(error) => {
                                return WireOutcome::Unsent(format!(
                                    "unbuildable request: {error}"
                                ));
                            }
                        };
                        if let Err(reason) = guard.begin() {
                            return WireOutcome::Unsent(reason);
                        }
                        let response = match client.execute(built).await {
                            Ok(response) => response,
                            Err(error) => return WireOutcome::Uncertain(error.to_string()),
                        };
                        if response.status() != StatusCode::TOO_MANY_REQUESTS {
                            // Bookkeeping only: a malformed rate header never sends the request again.
                            if hookable(&response) {
                                let mut hook = bucket.lock().await;
                                let _ = hook
                                    .post_hook(&response, &request, &no_callback, false)
                                    .await;
                            }
                            let outcome = settle(response).await;
                            if let WireOutcome::Created(created) = &outcome {
                                crate::services::legacy_body_census::transport::record_o_created(
                                    channel_id.get(),
                                    created.id,
                                    Some(started_at),
                                );
                            }
                            return outcome;
                        }
                        guard.throttled();
                        if !wait_out(&response, &bucket, &request).await {
                            return WireOutcome::Throttled;
                        }
                    }
                }),
            )
            .await
            .unwrap_or_else(WireOutcome::Unsent)
        }
    }
}

/// A message as history or a single read returns it.
#[derive(serde::Deserialize)]
struct Seen {
    id: MessageId,
    channel_id: ChannelId,
    author: Author,
    #[serde(default)]
    content: String,
    #[serde(default)]
    embeds: Vec<Embed>,
    #[serde(default)]
    nonce: Option<serde_json::Value>,
}

impl Seen {
    fn observed(self) -> ObservedMessage {
        // A sent embed stays counted even when its footer is gone, so the loss stays visible.
        let rich: Vec<Embed> = self
            .embeds
            .into_iter()
            .filter(|embed| embed.kind.as_deref().is_none_or(|kind| kind == "rich"))
            .collect();
        ObservedMessage {
            id: self.id.get(),
            channel_id: self.channel_id.get(),
            author_id: self.author.id.get(),
            content: self.content,
            rich_embeds: rich.len(),
            footers: rich
                .into_iter()
                .filter_map(|embed| Some(embed.footer?.text))
                .collect(),
            // Discord sends a nonce as a string or a number; an absent one stays absent.
            nonce: self.nonce.and_then(|nonce| match nonce {
                serde_json::Value::String(text) => Some(text),
                serde_json::Value::Number(number) => Some(number.to_string()),
                _ => None,
            }),
        }
    }
}

impl RepostHttp {
    /// One GET through the shared route bucket. `Ok(None)` is a 404; a 429 is an error, unretried.
    async fn get(
        &self,
        route: Route<'_>,
        params: Vec<(&'static str, String)>,
    ) -> Result<Option<reqwest::Response>, String> {
        let params = (!params.is_empty()).then_some(params);
        let request = Request::new(route, LightMethod::Get).params(params);
        let response = self.request_once(route, request, None).await?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => Ok(Some(response)),
            status => Err(format!("HTTP {status}")),
        }
    }

    async fn request_once(
        &self,
        route: Route<'_>,
        request: Request<'_>,
        multipart: Option<Multipart>,
    ) -> Result<reqwest::Response, String> {
        let limiter = self
            .http
            .ratelimiter
            .as_ref()
            .ok_or("no shared rate limiter")?;
        let bucket = Arc::clone(
            limiter
                .routes()
                .write()
                .await
                .entry(route.ratelimiting_bucket())
                .or_default(),
        );
        bucket.lock().await.pre_hook(&request, &no_callback).await;
        let built = request
            .clone()
            .multipart(multipart)
            .build(&self.client, self.http.token(), self.base.as_deref())
            .map_err(|error| error.to_string())?
            .build()
            .map_err(|error| error.to_string())?;
        let response = self
            .client
            .execute(built)
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        // Only do bookkeeping. This path never takes the hook's 429 retry.
        if status != StatusCode::TOO_MANY_REQUESTS && hookable(&response) {
            let mut hook = bucket.lock().await;
            let _ = hook
                .post_hook(&response, &request, &no_callback, false)
                .await;
        }
        Ok(response)
    }
}

fn ids(channel: u64, id: Option<u64>) -> Result<(ChannelId, Option<MessageId>), String> {
    let nonzero = channel != 0 && id != Some(0);
    nonzero
        .then(|| (ChannelId::new(channel), id.map(MessageId::new)))
        .ok_or_else(|| "a zero id".to_owned())
}

impl RepostHttp {
    /// What reads over `http` name as their credentials; a token change discards every pass.
    pub fn credentials_of(http: &serenity::Http) -> String {
        hex::encode(Sha256::digest(http.token().as_bytes()))[..16].to_owned()
    }
}

impl ProbeRead for RepostHttp {
    fn credentials(&self) -> String {
        Self::credentials_of(&self.http)
    }

    async fn message(&self, channel: u64, id: u64) -> Result<Option<ObservedMessage>, String> {
        let (channel_id, message_id) = ids(channel, Some(id))?;
        let message_id = message_id.ok_or("no message id")?;
        let route = Route::ChannelMessage {
            channel_id,
            message_id,
        };
        let Some(response) = self.get(route, Vec::new()).await? else {
            return Ok(None);
        };
        let seen: Seen = response.json().await.map_err(|error| error.to_string())?;
        Ok(Some(seen.observed()))
    }

    async fn history(
        &self,
        channel: u64,
        before: Option<u64>,
        limit: u8,
    ) -> Result<Vec<ObservedMessage>, String> {
        let (channel_id, before) = ids(channel, before)?;
        let mut params = vec![("limit", limit.to_string())];
        params.extend(before.map(|before| ("before", before.get().to_string())));
        let route = Route::ChannelMessages { channel_id };
        let response = self.get(route, params).await?.ok_or("HTTP 404 Not Found")?;
        let page: Vec<Seen> = response.json().await.map_err(|error| error.to_string())?;
        Ok(page.into_iter().map(Seen::observed).collect())
    }
}
