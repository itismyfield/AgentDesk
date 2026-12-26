use poise::serenity_prelude as serenity;
use reqwest::StatusCode;
use serenity::http::{Ratelimit, Request};
use std::future::Future;
use std::sync::{Arc, PoisonError};
use std::task::Poll;
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::Instant;

const MAX_IN_FLIGHT: usize = 10;
const START_GAP: Duration = Duration::from_millis(25);

static SLOTS: Semaphore = Semaphore::const_new(MAX_IN_FLIGHT);
static BACKGROUND: Semaphore = Semaphore::const_new(MAX_IN_FLIGHT - 2);
static LAST_START: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

#[derive(Default)]
struct Requests {
    queued: Arc<()>,
    running: Arc<()>,
}

tokio::task_local! {
    static REQUESTS: Arc<Requests>;
}

fn start_or_time_left() -> Option<Duration> {
    let mut last = LAST_START.lock().unwrap_or_else(PoisonError::into_inner);
    let left = last
        .and_then(|at| START_GAP.checked_sub(at.elapsed()))
        .filter(|left| !left.is_zero());
    if left.is_none() {
        *last = Some(Instant::now());
    }
    left
}

pub fn admitted<F: Future>(kind: &'static str, request: F) -> impl Future<Output = F::Output> {
    let request = Box::pin(request);
    async move {
        let since = Instant::now();
        let queued = REQUESTS.try_with(|r| r.queued.clone());
        let _background = match kind {
            "post" | "command" | "thread" => None,
            _ => Some(BACKGROUND.acquire().await),
        };
        let _slot = SLOTS.acquire().await;
        while let Some(left) = start_or_time_left() {
            tokio::time::sleep(left).await;
        }
        let wait_ms = since.elapsed().as_millis();
        if wait_ms > 1000 {
            tracing::warn!(kind = %kind, wait_ms, "Discord REST queue");
        }
        drop(queued);
        let _running = REQUESTS.try_with(|r| r.running.clone());
        request.await
    }
}

pub async fn within<F: Future>(limit: Duration, work: F) -> Option<F::Output> {
    let requests = REQUESTS.try_with(Arc::clone).unwrap_or_default();
    let mut work = Box::pin(REQUESTS.scope(Arc::clone(&requests), work));
    let mut expiry = Box::pin(tokio::time::sleep(limit));
    let mut paused = None;
    std::future::poll_fn(|cx| {
        if let Poll::Ready(output) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(output));
        }
        if Arc::strong_count(&requests.queued) > 1 && Arc::strong_count(&requests.running) == 1 {
            paused.get_or_insert_with(Instant::now);
            return Poll::Pending;
        }
        if let Some(since) = paused.take() {
            let deadline = expiry.deadline() + Instant::now().duration_since(since);
            expiry.as_mut().reset(deadline);
        }
        expiry.as_mut().poll(cx).map(|()| None)
    })
    .await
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

pub(crate) fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    seconds(response, "retry-after")?.ok()
}

fn hookable(response: &reqwest::Response) -> bool {
    ["retry-after", "x-ratelimit-reset-after"]
        .iter()
        .all(|name| !matches!(seconds(response, name), Some(Err(()))))
}

pub(crate) async fn post_hook(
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

pub(crate) async fn bucket(http: &serenity::Http, request: &Request<'_>) -> Arc<Mutex<Ratelimit>> {
    match http.ratelimiter.as_ref() {
        Some(limiter) => Arc::clone(
            limiter
                .routes()
                .write()
                .await
                .entry(request.route_ref().ratelimiting_bucket())
                .or_default(),
        ),
        None => Arc::default(),
    }
}

pub(crate) async fn execute(
    (http, client, base): (&serenity::Http, &reqwest::Client, Option<&str>),
    request: Request<'_>,
    kind: &'static str,
    retry: bool,
) -> serenity::Result<reqwest::Response> {
    let bucket = bucket(http, &request).await;
    loop {
        bucket.lock().await.pre_hook(&request, &|_| {}).await;
        let built = request.clone().build(client, http.token(), base)?;
        let response = admitted(kind, async { built.send().await }).await?;
        if (!retry && response.status() == StatusCode::TOO_MANY_REQUESTS)
            || !post_hook(&response, &bucket, &request).await
        {
            return Ok(response);
        }
    }
}
