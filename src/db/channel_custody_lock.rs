use crate::domain::intake_identity::OwnerIdentity;
use sqlx::{Postgres, Transaction};

pub async fn lock(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(id.advisory_key())
        .execute(&mut **tx)
        .await?;
    Ok(())
}
