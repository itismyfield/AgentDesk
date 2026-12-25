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
use tokio::time::Instant;

use crate::services::cluster::intake_router_hook::owner_record::output;
use crate::services::tui_o::repost::send::{
    AttemptGuard, BoundedTransport, CreatedMessage, RepostEnvelope, WireOutcome,
};
use crate::services::tui_o::writer::{PostOutcome, SeenMessage};
use probe::ProbeRead;
use probe::matcher::ObservedMessage;

// The read-only reader, declared beside its reads so it stays dormant with them.
#[path = "../../tui_o/repost/probe.rs"]
pub mod probe;

pub const UNSENT_LIMIT: Duration = Duration::from_secs(55);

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
    link_preview_flags: fn(Option<ChannelId>) -> serenity::MessageFlags,
    owner: Option<output::Scope>,
}

impl RepostHttp {
    /// Sends one multipart create-message request through the shared bucket, without retries.
    pub async fn send_message(&self, channel: u64, multipart: Multipart) -> PostOutcome {
        let route = Route::ChannelMessages {
            channel_id: ChannelId::new(channel),
        };
        let request = Request::new(route, LightMethod::Post);
        let response = match self.request_once(route, request, Some(multipart)).await {
            Ok(response) => response,
            Err(error) => return PostOutcome::Uncertain(error),
        };
        match settle(response).await {
            WireOutcome::Created(message) => PostOutcome::Created(SeenMessage {
                id: message.id,
                author_id: message.author_id,
                content: message.content,
            }),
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

    pub fn with_link_preview_flags(
        mut self,
        policy: fn(Option<ChannelId>) -> serenity::MessageFlags,
    ) -> Self {
        self.link_preview_flags = policy;
        self
    }

    pub fn new(http: Arc<serenity::Http>) -> Result<Self, Unsupported> {
        if crate::services::discord_http::is_loopback_override(&http) {
            let limited = serenity::HttpBuilder::new(http.token()).build();
            return Self::build(Arc::new(limited), http.proxy.clone());
        }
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
        let client = wire_client(base.is_some()).map_err(Unsupported::Client)?;
        Ok(Self {
            http,
            client,
            base,
            link_preview_flags: |_| serenity::MessageFlags::SUPPRESS_EMBEDS,
            owner: None,
        })
    }
}

pub fn wire_client(loopback: bool) -> Result<reqwest::Client, String> {
    let client = reqwest::Client::builder();
    let client = if loopback { client.no_proxy() } else { client };
    client
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .use_rustls_tls()
        .build()
        .map_err(|error| error.to_string())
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
    #[serde(flatten)]
    evidence: MessageEvidence,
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

#[derive(serde::Deserialize)]
struct MessageEvidence {
    #[serde(default)]
    embeds: Vec<Embed>,
    #[serde(default)]
    components: serde_json::Value,
    #[serde(default)]
    nonce: Option<serde_json::Value>,
}

impl MessageEvidence {
    fn markers(self, history: bool) -> (usize, Vec<String>, Option<String>) {
        let nonce = self.nonce.and_then(|nonce| match nonce {
            serde_json::Value::String(text) => Some(text),
            serde_json::Value::Number(number) => Some(number.to_string()),
            _ => None,
        });
        if let Some(proof) = crate::services::tui_o::repost::send::component_footer(
            &self.components,
            nonce.as_deref(),
        ) {
            return (0, vec![proof], nonce);
        }
        let mut count = 0;
        let mut footers = Vec::new();
        for embed in self.embeds {
            if !history || embed.kind.as_deref().is_none_or(|kind| kind == "rich") {
                count += 1;
                footers.extend(embed.footer.map(|f| f.text));
            }
        }
        (count, footers, nonce)
    }
}

async fn settle(response: reqwest::Response) -> WireOutcome {
    let status = response.status();
    if status.is_success() {
        return match response.json::<Posted>().await {
            Ok(posted) => WireOutcome::Created(CreatedMessage {
                id: posted.id.get(),
                author_id: posted.author.id.get(),
                content: posted.content,
                footers: posted.evidence.markers(false).1,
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

async fn before<T>(deadline: Option<Instant>, wait: impl Future<Output = T>) -> Option<T> {
    match deadline {
        Some(at) => tokio::time::timeout_at(at, wait).await.ok(),
        None => Some(wait.await),
    }
}

pub async fn create_message(
    (http, client, base): (&serenity::Http, &reqwest::Client, Option<&str>),
    channel_id: ChannelId,
    body: Vec<u8>,
    guard: &AttemptGuard,
    deadline: Option<Instant>,
) -> Result<reqwest::Response, WireOutcome> {
    let route = Route::ChannelMessages { channel_id };
    let request = Request::new(route, LightMethod::Post).body(Some(body));
    let build = || {
        let built = request.clone().build(client, http.token(), base);
        let built = built.map_err(|error| error.to_string())?.build();
        built.map_err(|error| error.to_string())
    };
    send_limited((http, client), &request, build, guard, deadline).await
}

pub async fn send_limited(
    (http, client): (&serenity::Http, &reqwest::Client),
    request: &Request<'_>,
    build: impl Fn() -> Result<reqwest::Request, String>,
    guard: &AttemptGuard,
    deadline: Option<Instant>,
) -> Result<reqwest::Response, WireOutcome> {
    let bucket = match http.ratelimiter.as_ref() {
        Some(limiter) => Arc::clone(
            limiter
                .routes()
                .write()
                .await
                .entry(request.route_ref().ratelimiting_bucket())
                .or_default(),
        ),
        None => Arc::default(),
    };
    let mut retry_at = None;
    loop {
        let turn = async { bucket.lock().await.pre_hook(request, &no_callback).await };
        if before(deadline, turn).await.is_none() {
            return Err(WireOutcome::Throttled(retry_at));
        }
        let built = build()
            .map_err(|error| WireOutcome::Unsent(format!("unbuildable request: {error}")))?;
        let mut sent = std::pin::pin!(crate::services::discord_http::admitted(async {
            guard.begin().map_err(WireOutcome::Unsent)?;
            let sent = client.execute(built).await;
            sent.map_err(|error| WireOutcome::Uncertain(error.to_string()))
        }));
        let response = match before(deadline, &mut sent).await {
            Some(response) => response?,
            None if guard.in_flight() => sent.await?,
            None => return Err(WireOutcome::Throttled(retry_at)),
        };
        if response.status() != StatusCode::TOO_MANY_REQUESTS {
            if hookable(&response) {
                let mut hook = bucket.lock().await;
                let _ = hook
                    .post_hook(&response, request, &no_callback, false)
                    .await;
            }
            return Ok(response);
        }
        guard.throttled();
        let wait = retry_after(&response);
        retry_at = wait.and_then(|wait| {
            chrono::Utc::now().checked_add_signed(chrono::Duration::from_std(wait).ok()?)
        });
        let now = Instant::now();
        let limit = deadline.map(|at| match wait {
            Some(wait) if now + wait >= at => now,
            _ => at,
        });
        if before(limit, wait_out(&response, &bucket, request)).await != Some(true) {
            return Err(WireOutcome::Throttled(retry_at));
        }
    }
}

pub async fn acquire_output(
    scope: Option<&output::Scope>,
    channel: u64,
    payload: &str,
    origin: Option<&output::Artifact>,
) -> Result<output::EffectGuard, WireOutcome> {
    let channel = channel.to_string();
    let acquired = output::acquire(scope, &channel, payload, origin);
    match tokio::time::timeout(UNSENT_LIMIT, acquired).await {
        Ok(Ok(guard)) => Ok(guard),
        Ok(Err(output::AcquireError::Withheld(reason))) => {
            Err(WireOutcome::Withheld(reason.into()))
        }
        Ok(Err(output::AcquireError::Database(error))) => {
            Err(WireOutcome::Unsent(error.to_string()))
        }
        Err(_) => Err(WireOutcome::Unsent("output owner check timed out".into())),
    }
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
        let flags = (self.link_preview_flags)(envelope.body.then_some(channel_id));
        let message = envelope.message(flags);
        let body = serde_json::to_vec(&message);
        async move {
            let hold =
                match acquire_output(scope.as_ref(), channel_id.get(), &payload, origin.as_ref())
                    .await
                {
                    Ok(hold) => hold,
                    Err(outcome) => return outcome,
                };
            hold.run(async move {
                let body = match body {
                    Ok(body) => body,
                    Err(error) => {
                        return WireOutcome::Unsent(format!("unencodable message: {error}"));
                    }
                };
                let sent = create_message(
                    (&http, &client, base.as_deref()),
                    channel_id,
                    body,
                    &guard,
                    None,
                );
                match sent.await {
                    Ok(response) => settle(response).await,
                    Err(outcome) => outcome,
                }
            })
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
    #[serde(flatten)]
    evidence: MessageEvidence,
}

impl Seen {
    fn observed(self) -> ObservedMessage {
        // A sent embed stays counted even when its footer is gone, so the loss stays visible.
        let (rich_embeds, footers, nonce) = self.evidence.markers(true);
        ObservedMessage {
            id: self.id.get(),
            channel_id: self.channel_id.get(),
            author_id: self.author.id.get(),
            content: self.content,
            rich_embeds,
            footers,
            nonce,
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
        let response = crate::services::discord_http::admitted(self.client.execute(built))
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
