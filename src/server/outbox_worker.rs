//! Background drain for durable message outbox and detached terminal custody.

pub(super) mod claim;

use super::outbox_actionable_delivery;
use crate::services::discord::health::HealthRegistry;
use claim::ClaimScope;
use sqlx::PgPool;
use std::sync::Arc;

pub(super) async fn message_outbox_loop(
    pg_pool: Arc<PgPool>,
    health_registry: Option<Arc<HealthRegistry>>,
) {
    use std::time::Duration;
    crate::services::legacy_body_census::ensure_ready().await;

    let Some(health_registry) = health_registry else {
        tracing::error!("[outbox] Health registry unavailable; message outbox worker stopped");
        return;
    };

    // Give Discord runtime bootstrap a brief head start before polling.
    tokio::time::sleep(Duration::from_secs(3)).await;
    tracing::info!("[outbox] Message outbox worker started (adaptive backoff 500ms-5s)");
    let claim_owner = format!(
        "message-outbox:{}:{}",
        std::env::var("HOSTNAME").unwrap_or_else(|_| "local".to_string()),
        std::process::id()
    );

    let mut poll_interval = Duration::from_millis(500);
    let max_interval = Duration::from_secs(5);
    // Periodic stale-row GC: prune old terminal rows so config rejections do not accumulate.
    let mut next_gc_at = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        tokio::time::sleep(poll_interval).await;

        crate::services::discord::terminal_delivery_custody::drain(health_registry.as_ref()).await;

        // #3651: the message outbox drain delivers headless terminal responses
        // — foreground turns enqueue here and synchronously block on the row
        // becoming `sent` — so this loop is NOT backpressured. Yielding it under
        // pool pressure would delay (and risk later duplicate-recovery of)
        // user-visible delivery. Only genuinely low-priority chore loops gate on
        // `background_should_yield`.

        if std::time::Instant::now() >= next_gc_at {
            match gc_outbox_once(pg_pool.as_ref()).await {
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
            next_gc_at = std::time::Instant::now() + Duration::from_secs(3600);
        }
        if drain_message_outbox_once(&pg_pool, &health_registry, &claim_owner).await == 0 {
            // No work: increase interval (up to max)
            poll_interval = (poll_interval.mul_f64(1.5)).min(max_interval);
            continue;
        }
        // Work found: reset to fast polling
        poll_interval = Duration::from_millis(500);
    }
}

/// Sends this node's own custody notices on every node, leader or not; never runs the GC.
pub(super) async fn custody_notice_owner_loop(
    pg_pool: Arc<PgPool>,
    health_registry: Arc<HealthRegistry>,
    owner_key: String,
) {
    use std::time::Duration;
    crate::services::legacy_body_census::ensure_ready().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let claim_owner = format!(
        "custody-notice-owner:{}:{}",
        std::env::var("HOSTNAME").unwrap_or_else(|_| "local".to_string()),
        std::process::id()
    );
    let scope = ClaimScope::CustodyOwner(owner_key);
    let mut poll_interval = Duration::from_millis(500);
    loop {
        tokio::time::sleep(poll_interval).await;
        let claimed = super::drain_message_outbox_batch_scoped(
            pg_pool.as_ref(),
            Some(claim_owner.as_str()),
            &scope,
            |row| {
                let (health_registry, pg_pool) = (health_registry.clone(), pg_pool.clone());
                async move {
                    outbox_actionable_delivery::deliver(&health_registry, pg_pool.as_ref(), &row)
                        .await
                }
            },
        )
        .await;
        poll_interval = if claimed == 0 {
            poll_interval.mul_f64(1.5).min(Duration::from_secs(5))
        } else {
            Duration::from_millis(500)
        };
    }
}

/// One stale-row GC pass of the leader loop; returns the held, failed and sent rows pruned.
pub(crate) async fn gc_outbox_once(pool: &PgPool) -> Result<(u64, u64, u64), sqlx::Error> {
    let stale = super::MESSAGE_OUTBOX_CLAIM_STALE_SECS;
    if let Err(error) = crate::services::discord::expire_custody_notices(pool, stale).await {
        tracing::warn!("[outbox] custody notice expiry failed: {error}");
    }
    crate::services::message_outbox::gc_stale_outbox_rows(pool).await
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

/// One leader-loop batch: every row except an input notice another host owns.
pub(super) async fn drain_message_outbox_batch_once<F, Fut>(
    pg_pool: &PgPool,
    claim_owner: Option<&str>,
    deliver: F,
) -> usize
where
    F: FnMut(super::PendingMessageOutboxRow) -> Fut,
    Fut: std::future::Future<Output = (String, String)>,
{
    let scope = ClaimScope::general();
    super::drain_message_outbox_batch_scoped(pg_pool, claim_owner, &scope, deliver).await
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

#[cfg(all(test, unix))]
mod custody_selection_pg_tests;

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
