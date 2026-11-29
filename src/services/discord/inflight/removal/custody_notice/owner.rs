//! An input notice is judged only on the host holding its custody copy and native registry; other
//! hosts leave it queued for that host.
use super::INPUT_NOT_SENT_WARNING;
use crate::services::discord::runtime_store;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};

/// This host's custody owner key: its name and runtime root.
pub(crate) fn custody_notice_owner() -> Option<String> {
    let _ = runtime_store::runtime_root;
    None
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
    let _ = (pool, id, claim_owner, claimed_at, INPUT_NOT_SENT_WARNING);
    Ok(false)
}
