use std::future::Future;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::Instant;

const MAX_IN_FLIGHT: usize = 10;
const START_GAP: Duration = Duration::from_millis(25);
const SLOT_HOLD_LIMIT: Duration = Duration::from_secs(10);

static SLOTS: Semaphore = Semaphore::const_new(MAX_IN_FLIGHT);
static NEXT_START: Mutex<Option<Instant>> = Mutex::new(None);

tokio::task_local! {
    static ADMITTED: ();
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
    let mut request = Box::pin(ADMITTED.scope((), request));
    async move {
        if ADMITTED.try_with(|()| ()).is_ok() {
            return request.await;
        }
        let slot = SLOTS.acquire().await;
        let delay = delay_until_start();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Ok(output) = tokio::time::timeout(SLOT_HOLD_LIMIT, &mut request).await {
            return output;
        }
        drop(slot);
        request.await
    }
}
