use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::Instant;

const MAX_IN_FLIGHT: usize = 10;
const START_GAP: Duration = Duration::from_millis(25);

static SLOTS: Semaphore = Semaphore::const_new(MAX_IN_FLIGHT);
static NEXT_START: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Default)]
struct Requests {
    queued: AtomicUsize,
    running: AtomicUsize,
}

impl Requests {
    fn only_queued(&self) -> bool {
        self.queued.load(Ordering::Relaxed) > 0 && self.running.load(Ordering::Relaxed) == 0
    }
}

tokio::task_local! {
    static REQUESTS: Arc<Requests>;
}

struct Counted<'a>(&'a AtomicUsize);

impl<'a> Counted<'a> {
    fn enter(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn delay_until_start() -> Duration {
    let now = Instant::now();
    let mut next = NEXT_START.lock().unwrap_or_else(PoisonError::into_inner);
    let latest = now + START_GAP * MAX_IN_FLIGHT as u32;
    let start = next.map_or(now, |next| next.clamp(now, latest));
    *next = Some(start + START_GAP);
    start - now
}

pub fn admitted<F: Future>(request: F) -> impl Future<Output = F::Output> {
    let request = Box::pin(request);
    async move {
        let requests = REQUESTS.try_with(Arc::clone).unwrap_or_default();
        let queued = Counted::enter(&requests.queued);
        let _slot = SLOTS.acquire().await;
        let delay = delay_until_start();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        drop(queued);
        let _running = Counted::enter(&requests.running);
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
        if requests.only_queued() {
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
