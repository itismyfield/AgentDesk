//! An input notice is judged only on the host holding its custody copy and native registry; the
//! row records that host so other hosts leave it to that host's drain.
use crate::services::discord::runtime_store;
use sqlx::{Postgres, Transaction};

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
