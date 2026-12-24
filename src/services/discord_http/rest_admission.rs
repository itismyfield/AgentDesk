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

tokio::task_local! {
    static QUEUED: Arc<AtomicUsize>;
}

struct Queued(Option<Arc<AtomicUsize>>);

impl Queued {
    fn enter() -> Self {
        let queued = QUEUED.try_with(Arc::clone).ok();
        if let Some(queued) = &queued {
            queued.fetch_add(1, Ordering::Relaxed);
        }
        Self(queued)
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        if let Some(queued) = &self.0 {
            queued.fetch_sub(1, Ordering::Relaxed);
        }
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
        let queued = Queued::enter();
        let _slot = SLOTS.acquire().await;
        let delay = delay_until_start();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        drop(queued);
        request.await
    }
}

pub async fn within<F: Future>(limit: Duration, work: F) -> Option<F::Output> {
    let queued = QUEUED.try_with(Arc::clone).unwrap_or_default();
    let mut work = Box::pin(QUEUED.scope(Arc::clone(&queued), work));
    let mut expiry = Box::pin(tokio::time::sleep(limit));
    let mut paused = None;
    std::future::poll_fn(|cx| {
        if let Poll::Ready(output) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(output));
        }
        if queued.load(Ordering::Relaxed) > 0 {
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
