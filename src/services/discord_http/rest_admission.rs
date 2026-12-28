use std::future::Future;
use std::sync::{Arc, PoisonError};
use std::task::Poll;
use std::time::Duration;
use tokio::sync::Semaphore;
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
