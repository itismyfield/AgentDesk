//! Restores stale intake rows from already persisted delivery evidence.

use crate::db::intake_outbox_delivery_proof::{
    mark_done_from_delivery_proof, settle_dispatched_unknown, try_lock_dispatched_for_proof,
};
use crate::services::discord::session_relay_sink::journal::judge_obligation_window;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReconcileOutcome {
    Done,
    Unknown,
    Unchanged,
}

pub(super) async fn reconcile_row(
    pool: &PgPool,
    outbox_id: i64,
    cutoff: DateTime<Utc>,
    heartbeat_fresh: DateTime<Utc>,
) -> Result<ReconcileOutcome, sqlx::Error> {
    let mut transaction = super::intake_delivery_sweep::begin_settlement_transaction(pool).await?;
    let outcome = reconcile_in_tx(&mut transaction, outbox_id, cutoff, heartbeat_fresh).await?;
    transaction.commit().await?;
    Ok(outcome)
}

async fn reconcile_in_tx(
    connection: &mut PgConnection,
    outbox_id: i64,
    cutoff: DateTime<Utc>,
    heartbeat_fresh: DateTime<Utc>,
) -> Result<ReconcileOutcome, sqlx::Error> {
    let obligations: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT obligation_id
           FROM public.delivery_journal_events
          WHERE event_kind = 'O'
            AND canonical_payload ->> 'intake_outbox_id' = $1
          ORDER BY obligation_id",
    )
    .bind(outbox_id.to_string())
    .fetch_all(&mut *connection)
    .await?;

    let mut delivered = false;
    for obligation_id in obligations {
        let judgment = judge_obligation_window(&mut *connection, obligation_id).await?;
        if judgment.delivered_outbox_id() == Some(outbox_id) {
            delivered = true;
            break;
        }
    }

    if !delivered {
        return Ok(
            if settle_dispatched_unknown(connection, outbox_id, cutoff, heartbeat_fresh).await? {
                ReconcileOutcome::Unknown
            } else {
                ReconcileOutcome::Unchanged
            },
        );
    }
    if !try_lock_dispatched_for_proof(connection, outbox_id).await? {
        return Ok(ReconcileOutcome::Unchanged);
    }
    let stale: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM public.intake_outbox
              WHERE id = $1 AND status = $3 AND dispatched_at < $2)",
    )
    .bind(outbox_id)
    .bind(cutoff)
    .bind(crate::db::intake_outbox_status::IntakeOutboxStatus::Dispatched)
    .fetch_one(&mut *connection)
    .await?;
    if !stale {
        return Ok(ReconcileOutcome::Unchanged);
    }
    Ok(
        if mark_done_from_delivery_proof(connection, outbox_id).await? {
            ReconcileOutcome::Done
        } else {
            ReconcileOutcome::Unchanged
        },
    )
}
