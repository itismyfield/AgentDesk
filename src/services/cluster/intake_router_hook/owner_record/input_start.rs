//! Whether a source is already in an owner's custody.
use super::custody;
use crate::db::replay_disposition::write;
use sqlx::PgPool;

pub async fn has_custody(
    pool: &PgPool,
    input: &write::CanonicalInput,
) -> Result<bool, sqlx::Error> {
    custody::lookup_source(pool, input)
        .await
        .map(|row| row.is_some())
}
