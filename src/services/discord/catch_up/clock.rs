use std::time::Instant;

use chrono::{DateTime, Utc};

pub(super) trait CatchUpClock: Send + Sync {
    fn sample(&self) -> (DateTime<Utc>, Instant);

    fn scan_gap(&self, pace: std::time::Duration) -> futures::future::BoxFuture<'_, ()> {
        Box::pin(async move {
            if !pace.is_zero() {
                tokio::time::sleep(pace).await;
            }
        })
    }
}

pub(super) struct SystemClock;

pub(super) static SYSTEM_CLOCK: SystemClock = SystemClock;

impl CatchUpClock for SystemClock {
    fn sample(&self) -> (DateTime<Utc>, Instant) {
        (Utc::now(), Instant::now())
    }
}
