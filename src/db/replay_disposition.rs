//! Unclassified starts, no-effect attempts without live permits and withheld requests block reruns.

use sqlx::PgPool;

/// The disposition of one receipt; `Ok(None)` when the row or its disposition is absent.
pub async fn receipt_disposition(
    pool: &PgPool,
    receipt_id: i64,
) -> Result<Option<String>, sqlx::Error> {
    let disposition: Option<Option<String>> =
        sqlx::query_scalar("SELECT replay_disposition FROM intake_outbox WHERE id = $1")
            .bind(receipt_id)
            .fetch_optional(pool)
            .await?;
    Ok(disposition.flatten())
}

pub mod receipt;
#[cfg(test)]
mod register_tests;
pub mod write;
#[cfg(test)]
mod write_tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "replay_disposition_tests.rs"]
pub mod tests;
