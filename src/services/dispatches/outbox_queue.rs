//! Dispatch outbox queue + state-transition service (#1694).
//!
//! Owns the worker that drains `dispatch_outbox` rows, calls the configured
//! notifier (real Discord transport in production, mock in tests), and
//! transitions row state (`pending` → `processing` → `done`/`failed`/retry)
//! plus the `task_dispatches.status = 'dispatched'` flip on first successful
//! notify. Extracted from `src/server/routes/dispatches/outbox.rs` so the
//! route layer no longer mixes raw SQL + queue semantics +
//! `crate::services::*` calls (route SRP audit, #1282).
//!
//! Claim eligibility is delegated to `crate::services::dispatches::outbox_claiming`.
//! Persistence still goes through `crate::db::dispatches::outbox`; this module
//! holds no SQL of its own.

use crate::db::dispatches::outbox::{
    DispatchOutboxRow, dispatch_notify_delivery_suppressed_pg, mark_dispatch_dispatched_pg,
    mark_outbox_done_pg, mark_outbox_failed_pg, schedule_outbox_retry_pg,
};
use crate::services::discord::health::health_port::SlotRowGuard;
use crate::services::dispatches::discord_delivery::DispatchNotifyDeliveryResult;
use crate::services::dispatches::outbox_claiming::claim_pending_dispatch_outbox_batch_pg;
use sqlx::PgPool;
use std::sync::Arc;
use tracing::Instrument as _;

#[path = "outbox_pressure.rs"]
mod pressure;

// ── Outbox worker trait ───────────────────────────────────────

/// Trait for outbox side-effects (Discord notifications, followups).
/// Extracted from `dispatch_outbox_loop` to allow mock injection in tests.
pub trait OutboxNotifier: Send + Sync {
    fn notify_dispatch(
        &self,
        agent_id: String,
        title: String,
        card_id: String,
        dispatch_id: String,
    ) -> impl std::future::Future<Output = Result<DispatchNotifyDeliveryResult, String>> + Send;

    fn handle_followup(
        &self,
        dispatch_id: String,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;

    fn sync_status_reaction(
        &self,
        dispatch_id: String,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;
}

/// Production notifier that calls the real Discord functions.
pub(crate) struct RealOutboxNotifier {
    pub(crate) pg_pool: Arc<PgPool>,
    slot_row_guard: SlotRowGuard,
}

impl RealOutboxNotifier {
    pub(crate) fn new(pg_pool: Arc<PgPool>, slot_row_guard: SlotRowGuard) -> Self {
        Self {
            pg_pool,
            slot_row_guard,
        }
    }
}

impl OutboxNotifier for RealOutboxNotifier {
    async fn notify_dispatch(
        &self,
        agent_id: String,
        title: String,
        card_id: String,
        dispatch_id: String,
    ) -> Result<DispatchNotifyDeliveryResult, String> {
        crate::services::dispatches::discord_delivery::send_dispatch_to_discord_with_pg_result(
            Some(self.pg_pool.as_ref()),
            self.slot_row_guard,
            &agent_id,
            &title,
            &card_id,
            &dispatch_id,
        )
        .await
    }

    async fn handle_followup(&self, dispatch_id: String) -> Result<(), String> {
        crate::services::dispatches::outbox_route::handle_completed_dispatch_followups_with_pg(
            Some(self.pg_pool.as_ref()),
            self.slot_row_guard,
            &dispatch_id,
        )
        .await
    }

    async fn sync_status_reaction(&self, dispatch_id: String) -> Result<(), String> {
        crate::services::dispatches::discord_delivery::sync_dispatch_status_reaction_with_pg(
            Some(self.pg_pool.as_ref()),
            &dispatch_id,
        )
        .await
    }
}

/// Backoff delays for outbox retries: 1m → 5m → 15m → 1h
const RETRY_BACKOFF_SECS: [i64; 4] = [60, 300, 900, 3600];
/// Maximum number of retries before marking as permanent failure.
const MAX_RETRY_COUNT: i64 = 4;
/// #1967: slot-busy errors are transient resource conflicts, not failures.
/// They should retry every 60s without consuming retry budget so a slot
/// release that lands mid-backoff isn't ignored for up to 1 hour.
const SLOT_BUSY_RETRY_SECS: i64 = 60;

fn is_transient_slot_busy_error(err: &str) -> bool {
    err.contains("has active dispatch")
}

/// Invariant: `dispatch_outbox_retry_count_in_bounds`.
///
/// `dispatch_outbox.retry_count` is a `bigint` (i64 in Rust) with
/// `MAX_RETRY_COUNT = 4`. A valid row satisfies `0 <= retry_count <=
/// MAX_RETRY_COUNT + 1`. The `+1` slack tolerates the one-tick window between
/// `new_count = retry_count + 1` and the status flip to `failed`. Violations
/// are observed via `record_invariant_check` — no panic in release. See
/// `docs/invariants.md`.
fn check_dispatch_outbox_retry_count_in_bounds(
    outbox_id: i64,
    dispatch_id: &str,
    retry_count: i64,
) {
    let ok = retry_count >= 0 && retry_count <= MAX_RETRY_COUNT + 1;
    crate::services::observability::record_invariant_check(
        ok,
        crate::services::observability::InvariantViolation {
            provider: None,
            channel_id: None,
            dispatch_id: Some(dispatch_id),
            session_key: None,
            turn_id: None,
            invariant: "dispatch_outbox_retry_count_in_bounds",
            code_location: "src/services/dispatches/outbox_queue.rs:check_dispatch_outbox_retry_count_in_bounds",
            message: "dispatch_outbox.retry_count is out of valid bounds",
            details: serde_json::json!({
                "outbox_id": outbox_id,
                "dispatch_id": dispatch_id,
                "retry_count": retry_count,
                "max_retry_count": MAX_RETRY_COUNT,
            }),
        },
    );
}

fn dispatch_delivery_result_json(result: &DispatchNotifyDeliveryResult) -> String {
    serde_json::to_string(result).unwrap_or_else(|error| {
        serde_json::json!({
            "status": "serialization_failed",
            "detail": error.to_string(),
            "dispatch_id": result.dispatch_id,
            "action": result.action,
        })
        .to_string()
    })
}

fn generic_outbox_delivery_result(
    dispatch_id: &str,
    action: &str,
    detail: impl Into<String>,
) -> DispatchNotifyDeliveryResult {
    DispatchNotifyDeliveryResult::success(dispatch_id, action, detail)
}

/// Process one batch of pending outbox entries.
/// Returns the number of entries processed (0 if queue was empty).
///
/// Retry/backoff policy (#209):
/// - On notifier success: mark entry as 'done'
/// - On notifier failure (retry_count < MAX_RETRY_COUNT): increment retry_count,
///   set next_attempt_at with exponential backoff, revert to 'pending'
/// - On max retry exceeded: mark as 'failed' (permanent failure)
/// - For 'notify' actions: manages dispatch_notified reservation atomically
pub async fn process_outbox_batch_with_pg<N: OutboxNotifier>(
    pg_pool: Option<&PgPool>,
    notifier: &N,
    claim_owner: Option<&str>,
) -> usize {
    let _ = notifier;
    let Some(pool) = pg_pool else {
        return 0;
    };
    let pending: Vec<DispatchOutboxRow> =
        claim_pending_dispatch_outbox_batch_pg(pool, claim_owner.unwrap_or("dispatch-outbox"))
            .await;

    let count = pending.len();
    for (
        id,
        dispatch_id,
        action,
        agent_id,
        card_id,
        title,
        retry_count,
        _,
        claim_owner,
        claimed_at,
    ) in pending
    {
        check_dispatch_outbox_retry_count_in_bounds(id, &dispatch_id, retry_count);
        if matches!(action.as_str(), "notify" | "followup") {
            let suppressed = match dispatch_notify_delivery_suppressed_pg(
                pool,
                &dispatch_id,
                &action,
            )
            .await
            {
                Ok(suppressed) => suppressed,
                // An unreadable gate never delivers: retry later without spending the budget.
                Err(error) => {
                    let error = format!("notify suppression lookup failed: {error}");
                    tracing::warn!(outbox_id = id, dispatch_id = %dispatch_id, %error, "[dispatch-outbox] notify gate unreadable");
                    let _ = schedule_outbox_retry_pg(
                        pool,
                        id,
                        &error,
                        retry_count,
                        SLOT_BUSY_RETRY_SECS,
                        &claim_owner,
                        claimed_at,
                    )
                    .await;
                    continue;
                }
            };
            if let Some(detail) = suppressed {
                let delivery_result = generic_outbox_delivery_result(&dispatch_id, &action, detail);
                let delivery_result_json = dispatch_delivery_result_json(&delivery_result);
                let _ = mark_outbox_done_pg(
                    pool,
                    id,
                    &delivery_result.status,
                    &delivery_result_json,
                    &claim_owner,
                    claimed_at,
                )
                .await;
                continue;
            }
        }

        let result = match action.as_str() {
            "notify" => {
                if let (Some(aid), Some(cid), Some(t)) =
                    (agent_id.clone(), card_id.clone(), title.clone())
                {
                    // Two-phase delivery guard (reservation + notified marker) is handled
                    // inside send_dispatch_to_discord, protecting all callers uniformly.
                    notifier
                        .notify_dispatch(aid, t, cid, dispatch_id.clone())
                        .await
                } else {
                    Err("missing agent_id, card_id, or title for notify action".into())
                }
            }
            "followup" => notifier
                .handle_followup(dispatch_id.clone())
                .await
                .map(|()| {
                    generic_outbox_delivery_result(
                        &dispatch_id,
                        "followup",
                        "followup handler completed",
                    )
                }),
            "status_reaction" => {
                // #750: narrow-path sync — sync_dispatch_status_reaction only
                // writes ❌ on failed/cancelled dispatches (command bot owns
                // ⏳/✅). Drains legacy rows correctly and covers repair paths
                // that bypass turn_bridge (queue/API cancel, orphan recovery).
                notifier
                    .sync_status_reaction(dispatch_id.clone())
                    .await
                    .map(|()| {
                        generic_outbox_delivery_result(
                            &dispatch_id,
                            "status_reaction",
                            "status reaction sync completed",
                        )
                    })
            }
            other => {
                tracing::warn!(
                    outbox_id = id,
                    dispatch_id = %dispatch_id,
                    action = %other,
                    "[dispatch-outbox] unknown action"
                );
                Err(format!("unknown action: {other}"))
            }
        };

        match result {
            Ok(delivery_result) => {
                let delivery_result_json = dispatch_delivery_result_json(&delivery_result);
                // Mark done + transition dispatch pending → dispatched
                let done = mark_outbox_done_pg(
                    pool,
                    id,
                    &delivery_result.status,
                    &delivery_result_json,
                    &claim_owner,
                    claimed_at,
                )
                .await;
                if done.is_ok() && action == "notify" {
                    if let Err(error) = mark_dispatch_dispatched_pg(pool, &dispatch_id).await {
                        tracing::error!(
                            outbox_id = id,
                            dispatch_id = %dispatch_id,
                            %error,
                            "[dispatch-outbox] post-notify bookkeeping: failed to mark dispatch as dispatched (it may already be dispatched)"
                        );
                    }
                }
            }
            Err(err) => {
                if is_transient_slot_busy_error(&err) {
                    tracing::info!(
                        outbox_id = id,
                        dispatch_id = %dispatch_id,
                        action = %action,
                        error = %err,
                        backoff_secs = SLOT_BUSY_RETRY_SECS,
                        "[dispatch-outbox] slot busy, retrying without consuming retry budget"
                    );
                    let _ = schedule_outbox_retry_pg(
                        pool,
                        id,
                        &err,
                        retry_count,
                        SLOT_BUSY_RETRY_SECS,
                        &claim_owner,
                        claimed_at,
                    )
                    .await;
                    continue;
                }
                let new_count = retry_count + 1;
                if new_count > MAX_RETRY_COUNT {
                    // Permanent failure — exhausted all 4 retries (1m → 5m → 15m → 1h)
                    tracing::error!(
                        outbox_id = id,
                        dispatch_id = %dispatch_id,
                        action = %action,
                        error = %err,
                        "[dispatch-outbox] permanent failure"
                    );
                    let delivery_result = DispatchNotifyDeliveryResult::permanent_failure(
                        &dispatch_id,
                        &action,
                        &err,
                    );
                    let delivery_result_json = dispatch_delivery_result_json(&delivery_result);
                    let _ = mark_outbox_failed_pg(
                        pool,
                        id,
                        &err,
                        new_count,
                        &delivery_result.status,
                        &delivery_result_json,
                        &claim_owner,
                        claimed_at,
                    )
                    .await;
                } else {
                    // Schedule retry with backoff (index = new_count - 1, since retry 1 uses BACKOFF[0])
                    let backoff_idx = (new_count - 1) as usize;
                    let backoff_secs = RETRY_BACKOFF_SECS.get(backoff_idx).copied().unwrap_or(3600);
                    tracing::warn!(
                        outbox_id = id,
                        dispatch_id = %dispatch_id,
                        action = %action,
                        retry = new_count,
                        max_retries = MAX_RETRY_COUNT,
                        backoff_secs = backoff_secs,
                        error = %err,
                        "[dispatch-outbox] retry scheduled"
                    );
                    let _ = schedule_outbox_retry_pg(
                        pool,
                        id,
                        &err,
                        new_count,
                        backoff_secs,
                        &claim_owner,
                        claimed_at,
                    )
                    .await;
                }
            }
        }
    }
    count
}

/// Worker loop that drains dispatch_outbox and executes Discord side-effects.
///
/// This is the SINGLE place where dispatch-related Discord HTTP calls originate.
/// All other code paths insert into the outbox table and return immediately.
pub async fn dispatch_outbox_loop(
    pg_pool: Arc<PgPool>,
    slot_row_guard: SlotRowGuard,
    claim_owner: String,
    cluster_runtime: crate::services::cluster::node_registry::ClusterRuntime,
    cluster_config: crate::config::ClusterConfig,
) {
    use std::time::{Duration, Instant};

    // Wait for server to be ready
    tokio::time::sleep(Duration::from_secs(3)).await;
    tracing::info!(
        claim_owner,
        "[dispatch-outbox] Worker started (adaptive backoff 500ms-5s)"
    );

    let sampled_pool = pg_pool.clone();
    let notifier = RealOutboxNotifier::new(pg_pool, slot_row_guard);
    let mut pressure = pressure::OutboxPressure::new(Instant::now());
    let wake_interval =
        Duration::from_secs(cluster_config.dispatch_routing.wake_interval_secs.max(1));
    let mut last_wake = Instant::now() - wake_interval;
    // Pool samples run on their own timer so a drain blocked in acquire cannot stall them.
    crate::logging::pg_census::sampling_pool_while(sampled_pool.as_ref(), async move {
        loop {
            tokio::time::sleep(pressure.poll_interval()).await;

            // #3651: under foreground pool pressure, back this background drain off
            // to the max poll interval and skip this tick entirely. Outbox claiming
            // is the AC-named contention source; it self-resumes on the next tick
            // once in_flight drops below the background budget. Foreground turn
            // ingestion never goes through this loop, so backing off never delays a
            // turn relay.
            let snapshot = crate::db::postgres::pressure_snapshot(notifier.pg_pool.as_ref());
            if pressure.yield_tick(snapshot, &claim_owner, Instant::now()) {
                crate::logging::pg_census::record_yield(notifier.pg_pool.as_ref(), snapshot);
                continue;
            }

            async {
                if cluster_runtime.is_leader() && last_wake.elapsed() >= wake_interval {
                    match crate::services::dispatches::wait_queue::wake_waiting_dispatch_outbox_pg(
                        notifier.pg_pool.as_ref(),
                        &cluster_config,
                        "periodic",
                    )
                    .await
                    {
                        Ok(summary) if !summary.is_empty() => {
                            tracing::info!(
                                trigger = summary.trigger,
                                reassigned = summary.reassigned,
                                timed_out = summary.timed_out,
                                still_waiting = summary.still_waiting,
                                "[dispatch-outbox] wait queue wake-up"
                            );
                        }
                        Ok(_) => {}
                        Err(error) => tracing::warn!(
                            error,
                            "[dispatch-outbox] wait queue periodic wake-up failed"
                        ),
                    }
                    last_wake = Instant::now();
                }

                pressure
                    .drain(
                        process_outbox_batch_with_pg(
                            Some(notifier.pg_pool.as_ref()),
                            &notifier,
                            Some(&claim_owner),
                        ),
                        Instant::now,
                    )
                    .await;
            }
            .instrument(crate::logging::pg_census::path("dispatch_outbox"))
            .await;
        }
    })
    .await
}

#[cfg(test)]
#[path = "outbox_queue_replay_tests.rs"]
mod replay_hold_tests;
