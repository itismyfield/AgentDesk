//! Background drain for durable message outbox and detached terminal custody.

pub(super) mod claim;

use super::{drain_message_outbox_batch_once, outbox_actionable_delivery};
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::pg_wakeup::{self, Topic};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

const BUSY_RETRY: Duration = Duration::from_millis(500);
const WORK_RETRY: Duration = Duration::from_secs(5);

pub(super) async fn message_outbox_loop(
    pg_pool: Arc<PgPool>,
    health_registry: Option<Arc<HealthRegistry>>,
) {
    crate::services::legacy_body_census::ensure_ready().await;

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
    let mut next_custody = next_queue;
    let mut next_gc_at = next_queue + Duration::from_secs(60);
    loop {
        let (custody_added, drain_custody) =
            crate::services::discord::terminal_delivery_custody::drain(health_registry.as_ref());
        tokio::select! {
            () = wait_for_outbox_batch(wakeup.changed(), next_queue) => {
                next_queue = Instant::now();
            }
            () = custody_added => {
                next_custody = Instant::now();
            }
            () = tokio::time::sleep_until(next_custody.min(next_gc_at)) => {}
        }
        if next_custody <= Instant::now() {
            let remaining = drain_custody.await;
            next_custody = Instant::now()
                + if remaining {
                    WORK_RETRY
                } else {
                    pg_wakeup::FALLBACK
                };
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

/// One claim/deliver/settle cycle with the production delivery; returns the rows claimed.
pub(crate) async fn drain_message_outbox_once(
    pg_pool: &Arc<PgPool>,
    health_registry: &Arc<HealthRegistry>,
    claim_owner: &str,
) -> usize {
    crate::services::legacy_body_census::ensure_ready().await;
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

pub(super) async fn fence_delivery(
    pool: &PgPool,
    row: &super::PendingMessageOutboxRow,
) -> Result<crate::services::message_outbox_circuit_authority::DeliveryFenceOutcome, sqlx::Error> {
    use crate::services::message_outbox_circuit_authority::fence_claimed_delivery;
    if row.source == "boot_custody_notice"
        && row.reason_code.as_deref() == Some("boot_custody.notice")
    {
        return crate::services::discord::fence_custody_notice(
            pool,
            row.id,
            &row.target,
            row.session_key.as_deref().unwrap_or_default(),
            (&row.claim_owner, row.claimed_at),
        )
        .await;
    }
    fence_claimed_delivery(pool, row.id, &row.claim_owner, row.claimed_at).await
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

    #[tokio::test]
    async fn output_origin_stampless_current_owner_outbox_pg() {
        use crate::services::cluster::intake_router_hook::owner_record::output::tests::fixture;
        use crate::services::message_outbox::{self, OutboxMessage};
        use std::sync::Arc;
        let (_db, pool, _origin) = fixture("72280700").await;
        let mut tx = pool.begin().await.unwrap();
        let id = message_outbox::enqueue_outbox_pg_on_tx(
            &mut tx,
            OutboxMessage {
                target: "channel:72280700",
                content: "legacy answer",
                bot: "notify",
                source: "headless_turn",
                reason_code: Some("headless.delivery"),
                session_key: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mock = Discord::new().await;
        let registry = mock.registry().await;
        let pool = Arc::new(pool);
        assert_eq!(
            super::drain_message_outbox_once(&pool, &registry, "stampless-consumer").await,
            1
        );
        let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
        assert_eq!(status, "held");
        assert!(mock.posts().is_empty());
    }
}

#[cfg(test)]
mod guard_retry_pg_tests;
