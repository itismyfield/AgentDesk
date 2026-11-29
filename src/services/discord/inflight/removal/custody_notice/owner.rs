//! An input notice is judged only on the host holding its custody copy and native registry; the
//! row records that host so other hosts leave it to that host's drain.
use crate::services::discord::runtime_store;
use sqlx::{PgPool, Postgres, Transaction};

/// This host's custody owner key: its name and runtime root.
pub(crate) fn custody_notice_owner() -> Option<String> {
    let root = runtime_store::runtime_root()?;
    let host = crate::services::platform::hostname_short();
    Some(format!("{host}:{}", root.display()))
}

/// Stamps an input notice row with the host that can judge it.
pub(super) async fn stamp(tx: &mut Transaction<'_, Postgres>, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE message_outbox SET custody_notice_owner=$2 WHERE id=$1")
        .bind(id)
        .bind(custody_notice_owner())
        .execute(&mut **tx)
        .await
        .map(drop)
}

/// Settles owned input notices past created_at + RETENTION into the expirable held contract,
/// which the held clause of the same GC pass deletes; a live lease, fenced or not, is left alone.
pub(crate) async fn expire_custody_notices(
    pool: &PgPool,
    stale_secs: i64,
) -> Result<u64, sqlx::Error> {
    let retention = crate::services::maintenance::runtime_retention::RETENTION.as_secs() as i64;
    sqlx::query(
        "UPDATE message_outbox
            SET status = 'held',
                claim_owner = NULL,
                claimed_at = NULL,
                next_attempt_at = NULL,
                dedupe_expires_at = created_at + ($1::bigint * INTERVAL '1 second')
          WHERE source = 'boot_custody_notice'
            AND reason_code = 'boot_custody.notice'
            AND custody_notice_owner IS NOT NULL
            AND created_at + ($1::bigint * INTERVAL '1 second') <= NOW()
            AND (status = 'pending'
                 OR (status = 'processing'
                     AND (claimed_at IS NULL
                          OR claimed_at <= NOW() - ($2::bigint * INTERVAL '1 second'))))",
    )
    .bind(retention)
    .bind(stale_secs)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}
