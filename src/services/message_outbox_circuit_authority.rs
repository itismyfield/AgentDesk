use sqlx::PgPool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryFenceOutcome {
    Cleared,
    /// The lease (`claim_owner`/`claimed_at`) no longer matches or the row left
    /// `processing`: a stale worker performed no mutation and must NOT deliver.
    LeaseLost,
}

pub async fn fence_claimed_delivery(
    pool: &PgPool,
    outbox_id: i64,
    claim_owner: &str,
    claimed_at: chrono::DateTime<chrono::Utc>,
) -> Result<DeliveryFenceOutcome, sqlx::Error> {
    let cleared = sqlx::query(
        "UPDATE message_outbox SET delivery_fence_checked_at=NOW()
          WHERE id=$1 AND claim_owner=$2 AND claimed_at=$3 AND status='processing'",
    )
    .bind(outbox_id)
    .bind(claim_owner)
    .bind(claimed_at)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(if cleared == 1 {
        DeliveryFenceOutcome::Cleared
    } else {
        DeliveryFenceOutcome::LeaseLost
    })
}
