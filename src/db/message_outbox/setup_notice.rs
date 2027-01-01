use super::routine_incident::Lease;
use sqlx::{PgConnection, PgPool};

pub const POST: &str = "retained.setup";
pub const CLEAR: &str = "retained.setup.clear";

pub fn handles(source: &str, reason: Option<&str>) -> bool {
    source == "retained_input_notice" && matches!(reason, Some(POST | CLEAR))
}

pub async fn clear_setup_notice(connection: &mut PgConnection, id: i64) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE message_outbox SET reason_code=$2,
           status=CASE WHEN delivery_fence_checked_at IS NULL THEN 'sent'
                       WHEN status='processing' THEN status ELSE 'pending' END,
           sent_at=CASE WHEN delivery_fence_checked_at IS NULL THEN NOW() END,
           claim_owner=CASE WHEN delivery_fence_checked_at IS NOT NULL AND status='processing' THEN claim_owner END,
           claimed_at=CASE WHEN delivery_fence_checked_at IS NOT NULL AND status='processing' THEN claimed_at END,
           retry_count=0,next_attempt_at=NULL,error=NULL
         WHERE id=$1 AND source='retained_input_notice' AND reason_code=$3",
    )
    .bind(id)
    .bind(CLEAR)
    .bind(POST)
    .execute(connection)
    .await
    .map(drop)
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Proof {
    pub reason_code: String,
    pub claimed_at: chrono::DateTime<chrono::Utc>,
    pub attempted: bool,
    pub empty_history_can_settle: bool,
    pub message_id: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub async fn begin(
    pool: &PgPool,
    lease: Lease<'_>,
    minimum_quiet_secs: i64,
) -> sqlx::Result<Option<Proof>> {
    sqlx::query_as(
        "WITH prior AS (
            SELECT id,reason_code,delivery_fence_checked_at IS NOT NULL AS attempted,
                   (delivery_fence_checked_at IS NULL OR (retry_count>0 AND delivery_fence_checked_at <= NOW()-($4::bigint * INTERVAL '1 second'))) AS empty_history_can_settle,
                   transport_message_id AS message_id,created_at FROM message_outbox
             WHERE id=$1 AND claim_owner=$2 AND claimed_at=$3 AND status='processing'
               AND source='retained_input_notice' AND reason_code IN ('retained.setup','retained.setup.clear') FOR UPDATE
         ) UPDATE message_outbox m SET delivery_fence_checked_at=CASE WHEN prior.reason_code='retained.setup' THEN NOW() ELSE m.delivery_fence_checked_at END,claimed_at=NOW()
           FROM prior WHERE m.id=prior.id RETURNING prior.reason_code,m.claimed_at,prior.attempted,prior.empty_history_can_settle,prior.message_id,prior.created_at",
    )
    .bind(lease.id)
    .bind(lease.claim_owner)
    .bind(lease.claimed_at)
    .bind(minimum_quiet_secs)
    .fetch_optional(pool)
    .await
}

pub async fn finish(
    pool: &PgPool,
    lease: Lease<'_>,
    reason: &str,
    message_id: Option<&str>,
    failure: Option<(&str, i64, Option<i64>)>,
) -> sqlx::Result<bool> {
    let (error, count, backoff) = failure.map_or((None, 0, None), |(why, count, delay)| {
        (Some(why), count, delay)
    });
    let result = leased_update!(lease,
        "transport_message_id=COALESCE($5,transport_message_id),
         status=CASE WHEN reason_code<>$4 OR $8::bigint IS NOT NULL THEN 'pending'
                     WHEN $6::text IS NOT NULL THEN 'held' ELSE 'sent' END,
         sent_at=CASE WHEN reason_code=$4 AND $6 IS NULL THEN NOW() END,
         retry_count=CASE WHEN reason_code=$4 THEN $7::bigint ELSE 0 END,
         next_attempt_at=CASE WHEN reason_code=$4 THEN NOW()+($8 * INTERVAL '1 second') END,
         error=CASE WHEN reason_code=$4 THEN $6 END,claimed_at=NULL,claim_owner=NULL",
        " AND status='processing' AND source='retained_input_notice' AND reason_code IN ('retained.setup','retained.setup.clear')"
    ).bind(reason).bind(message_id).bind(error).bind(count).bind(backoff).execute(pool).await?;
    Ok(result.rows_affected() == 1)
}
