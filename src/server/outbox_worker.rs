pub(super) mod claim;
pub(super) mod settle;

use super::{drain_message_outbox_batch_once, outbox_actionable_delivery};
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::pg_wakeup::{self, Topic};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

const BUSY_RETRY: Duration = Duration::from_millis(500);
const WORK_RETRY: Duration = Duration::from_secs(5);

pub(crate) async fn message_outbox_loop(
    pg_pool: Arc<PgPool>,
    health_registry: Option<Arc<HealthRegistry>>,
) {
    let Some(health_registry) = health_registry else {
        tracing::error!("[outbox] Health registry unavailable; message outbox worker stopped");
        return;
    };

    let mut wakeup = pg_wakeup::subscribe(&pg_pool, Topic::Outbox);
    tokio::time::sleep(Duration::from_secs(3)).await;
    tracing::info!("[outbox] Message outbox worker started (Postgres wakeups, 60s fallback)");
    let claim_owner = format!(
        "message-outbox:{}:{}",
        std::env::var("HOSTNAME").unwrap_or_else(|_| "local".to_string()),
        std::process::id()
    );

    let mut next_queue = Instant::now();
    let mut next_gc_at = next_queue + Duration::from_secs(60);
    loop {
        tokio::select! {
            () = wait_for_outbox_batch(wakeup.changed(), next_queue) => {
                next_queue = Instant::now();
            }
            () = tokio::time::sleep_until(next_gc_at) => {}
        }

        if Instant::now() >= next_gc_at {
            match crate::services::message_outbox::gc_stale_outbox_rows(pg_pool.as_ref()).await {
                Ok((held, failed, sent)) if held + failed + sent > 0 => {
                    tracing::info!(
                        held_pruned = held,
                        failed_pruned = failed,
                        sent_pruned = sent,
                        "[outbox] gc swept stale message_outbox rows"
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!("[outbox] gc failed: {error}");
                }
            }
            if let Err(error) =
                crate::services::message_outbox::routine_incident::close_abandoned_posting(
                    pg_pool.as_ref(),
                )
                .await
            {
                tracing::warn!("[outbox] abandoned incident posting sweep failed: {error}");
            }
            next_gc_at = Instant::now() + Duration::from_secs(3600);
        }
        if next_queue <= Instant::now() {
            let delay = if drain_message_outbox_once(&pg_pool, &health_registry, &claim_owner).await
                != 0
            {
                BUSY_RETRY
            } else {
                match claim::next_wakeup_delay(&pg_pool, pg_wakeup::FALLBACK, BUSY_RETRY).await {
                    Ok(delay) => delay,
                    Err(error) => {
                        tracing::warn!(%error, "[outbox] could not read next delivery deadline");
                        WORK_RETRY
                    }
                }
            };
            next_queue = Instant::now() + delay;
        }
    }
}

async fn wait_for_outbox_batch(wake: impl std::future::Future<Output = ()>, deadline: Instant) {
    tokio::select! {
        () = wake => {},
        () = tokio::time::sleep_until(deadline) => {},
    }
}

pub(crate) async fn drain_message_outbox_once(
    pg_pool: &Arc<PgPool>,
    health_registry: &Arc<HealthRegistry>,
    claim_owner: &str,
) -> usize {
    drain_message_outbox_batch_once(pg_pool.as_ref(), Some(claim_owner), {
        let health_registry = health_registry.clone();
        let pg_pool = pg_pool.clone();
        move |row| {
            let health_registry = health_registry.clone();
            let pg_pool = pg_pool.clone();
            async move {
                outbox_actionable_delivery::deliver(&health_registry, pg_pool.as_ref(), &row).await
            }
        }
    })
    .await
}

impl super::PendingMessageOutboxRow {
    pub(super) fn delivery_ids(&self) -> (String, String) {
        let reason = self
            .reason_code
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("message");
        let session = self
            .session_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(self.target.as_str());
        (
            format!("message_outbox:{}:{reason}:{session}", self.source),
            format!("message_outbox:{}:deliver", self.id),
        )
    }
}

#[cfg(test)]
mod attachment_pg_tests;

#[cfg(test)]
mod session_notice_pg_tests;

#[cfg(test)]
pub(crate) mod origin_fixture {
    pub(crate) use super::session_notice_pg_tests::Discord;
}

#[cfg(test)]
mod guard_retry_pg_tests;
