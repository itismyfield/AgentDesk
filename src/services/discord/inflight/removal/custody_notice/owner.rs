//! An input notice is judged only on the host holding its custody copy and native registry; other
//! hosts leave it queued for that host.
use super::INPUT_NOT_SENT_WARNING;
use crate::services::discord::runtime_store;
use chrono::{DateTime, Utc};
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

/// Puts back, unsent, an input notice this host holds no copy of, for its owner to claim.
pub(super) async fn release_remote_input(
    pool: &PgPool,
    id: i64,
    (claim_owner, claimed_at): (&str, DateTime<Utc>),
) -> Result<bool, sqlx::Error> {
    let released = sqlx::query(
        "UPDATE message_outbox
            SET status='pending', claim_owner=NULL, claimed_at=NULL, next_attempt_at=NULL
          WHERE id=$1 AND status='processing' AND claim_owner=$2 AND claimed_at=$3
            AND split_part(content, chr(10), 1) = $4 AND FALSE",
    )
    .bind(id)
    .bind(claim_owner)
    .bind(claimed_at)
    .bind(INPUT_NOT_SENT_WARNING)
    .execute(pool)
    .await?;
    Ok(released.rows_affected() == 1)
}
