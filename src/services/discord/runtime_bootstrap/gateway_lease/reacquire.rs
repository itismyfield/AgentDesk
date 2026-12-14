use std::future::{Future, pending};
use std::time::Duration;

use adk_base::domain::failure_policy::{Disposition, Failure, RetryBudget, resolve};
use tokio::time::Instant;

pub(super) const CAP: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
pub(super) struct Window(Instant);

impl Window {
    pub(super) fn begin() -> Self {
        Self(Instant::now())
    }

    pub(super) async fn expired(window: Option<Self>) {
        match window {
            Some(window) => tokio::time::sleep_until(window.0 + CAP).await,
            None => pending().await,
        }
    }

    pub(super) async fn proof<F: Future>(self, future: F) -> Option<F::Output> {
        let deadline = self.0 + CAP;
        if Instant::now() >= deadline {
            return None;
        }
        let result = tokio::time::timeout_at(deadline, future).await.ok()?;
        (Instant::now() < deadline).then_some(result)
    }

    pub(super) fn alarm(self, provider: &str, lock_id: i64) -> Disposition {
        let elapsed = self.0.elapsed();
        resolve(
            Failure::Transient(RetryBudget::Time { elapsed, cap: CAP }),
            |alarm| {
                tracing::error!(
                    provider,
                    lock_id,
                    elapsed_ms = elapsed.as_millis() as u64,
                    ?alarm,
                    "gateway lease re-acquire cap reached; fencing unproved transport"
                );
            },
        )
    }
}
