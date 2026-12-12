use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::requests::{PublicationState, RequestRow};

#[derive(sqlx::FromRow)]
pub struct Thread {
    pub request_id: Uuid,
    pub state: PublicationState,
    pub forum_id: String,
    pub provider_bot_id: String,
    pub provider_application_id: String,
    pub forum_thread_id: Option<String>,
    pub forum_message_id: Option<String>,
    pub button_handles: Vec<String>,
    pub reply_cursor: Option<String>,
}

pub async fn publication(pool: &PgPool, id: Uuid) -> Result<Option<Thread>, sqlx::Error> {
    sqlx::query_as("SELECT * FROM decision_publications WHERE request_id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn thread_request(
    pool: &PgPool,
    thread: u64,
    bot: u64,
    application: u64,
    starter: Option<u64>,
) -> Result<Option<Thread>, sqlx::Error> {
    sqlx::query_as(
        "SELECT * FROM decision_publications WHERE forum_thread_id = $1 AND provider_bot_id = $2
         AND provider_application_id = $3 AND ($4::TEXT IS NULL OR forum_message_id = $4)",
    )
    .bind(thread.to_string())
    .bind(bot.to_string())
    .bind(application.to_string())
    .bind(starter.map(|id| id.to_string()))
    .fetch_optional(pool)
    .await
}

pub async fn live_items(pool: &PgPool, bot: u64, app: u64) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT r.request_id FROM decision_requests r
         LEFT JOIN decision_publications p USING (request_id)
         WHERE p.request_id IS NULL OR
           (p.provider_bot_id = $1 AND p.provider_application_id = $2 AND
             (p.state IN ('posting', 'disabled', 'activating', 'open', 'selected')
              OR (p.state = 'closed' AND EXISTS (SELECT 1 FROM decision_input_events e
                  WHERE e.request_id = p.request_id AND e.pending_text IS NOT NULL))))
         ORDER BY r.created_at",
    )
    .bind(bot.to_string())
    .bind(app.to_string())
    .fetch_all(pool)
    .await
}

pub async fn rendered(
    pool: &PgPool,
    id: Uuid,
    from: PublicationState,
    to: PublicationState,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE decision_publications SET state = $3 WHERE request_id = $1 AND state = $2")
        .bind(id)
        .bind(from)
        .bind(to)
        .execute(pool)
        .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
pub struct Selection {
    pub option_ordinal: i16,
    pub state: String,
}

pub async fn selection(pool: &PgPool, id: Uuid) -> Result<Option<Selection>, sqlx::Error> {
    sqlx::query_as(
        "SELECT e.option_ordinal, a.state FROM decision_input_events e
         JOIN decision_delivery_attempts a USING (event_id)
         WHERE e.request_id = $1 AND e.option_ordinal IS NOT NULL",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn pending(pool: &PgPool, id: Uuid) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT e.event_id, e.pending_text FROM decision_input_events e
         JOIN decision_delivery_attempts a USING (event_id)
         WHERE e.request_id = $1 AND a.state = 'not_started' AND e.pending_text IS NOT NULL
         ORDER BY e.admission_sequence",
    )
    .bind(id)
    .fetch_all(pool)
    .await
}

async fn lock_open(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<bool, sqlx::Error> {
    let state: PublicationState = sqlx::query_scalar(
        "SELECT state FROM decision_publications WHERE request_id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if !matches!(state, PublicationState::Activating | PublicationState::Open) {
        return Ok(false);
    }
    sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM decision_input_events
                            WHERE request_id = $1 AND option_ordinal IS NOT NULL)",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
}

pub async fn admit(
    pool: &PgPool,
    request: &RequestRow,
    actor: u64,
    ordinal: Option<i16>,
    message: u64,
    text: &str,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    if !lock_open(&mut tx, request.request_id).await? {
        return Ok(false);
    }
    let event = Uuid::new_v4();
    let (kind, key, origin) = match ordinal {
        Some(_) => (
            "selection",
            format!("selection:{}", request.request_id),
            format!("decision:{event}"),
        ),
        None => (
            "opinion",
            format!("opinion:{message}"),
            format!("decision:{event}:opinion:{message}"),
        ),
    };
    let inserted = sqlx::query(
        "WITH admitted AS (
             INSERT INTO decision_input_events
                 (event_id, kind, source_key, origin, requester_agent_id, logical_channel_id,
                  actor_user_id, text_sha256, request_id, option_ordinal, pending_text, source_message_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
             ON CONFLICT DO NOTHING RETURNING event_id
         )
         INSERT INTO decision_delivery_attempts (event_id) SELECT event_id FROM admitted",
    )
    .bind(event)
    .bind(kind)
    .bind(key)
    .bind(origin)
    .bind(&request.agent_id)
    .bind(&request.logical_channel_id)
    .bind(actor.to_string())
    .bind(hex::encode(Sha256::digest(text.as_bytes())))
    .bind(request.request_id)
    .bind(ordinal)
    .bind(text)
    .bind(message.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(inserted.rows_affected() == 1)
}

pub async fn save_cursor(pool: &PgPool, id: Uuid, high: u64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE decision_publications SET reply_cursor = $2 WHERE request_id = $1")
        .bind(id)
        .bind(high.to_string())
        .execute(pool)
        .await?;
    Ok(())
}
