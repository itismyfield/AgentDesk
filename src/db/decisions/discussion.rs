use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::requests::RequestRow;

pub async fn live_requests(pool: &PgPool, bot: u64, app: u64) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT r.request_id FROM decision_requests r
         LEFT JOIN decision_publications p USING (request_id)
         WHERE (p.request_id IS NULL AND r.closed_at IS NULL)
            OR (p.provider_bot_id = $1 AND p.provider_application_id = $2 AND (
                p.state = 'posting'
                OR (p.state = 'disabled' AND p.moderated_at IS NULL)
                OR EXISTS (SELECT 1 FROM decision_input_events e
                           JOIN decision_delivery_attempts a USING (event_id)
                           WHERE e.request_id = r.request_id
                             AND (a.state NOT IN ('delivered', 'failed', 'unknown_closed')
                                  OR (e.kind = 'opinion'
                                      AND a.detail IS DISTINCT FROM 'request_closed'
                                      AND NOT EXISTS (SELECT 1 FROM decision_followups f
                                                      WHERE f.request_id = r.request_id
                                                        AND f.kind = 'notice'
                                                        AND f.idempotency_key = e.source_message_id))))
                OR EXISTS (SELECT 1 FROM decision_followups f
                           JOIN message_outbox o ON o.id = f.outbox_id
                           WHERE f.request_id = r.request_id
                             AND o.transport_state IN ('posting', 'unknown')
                             AND f.created_at > NOW() - INTERVAL '1 day')))
         ORDER BY r.created_at",
    )
    .bind(bot.to_string())
    .bind(app.to_string())
    .fetch_all(pool)
    .await
}

pub async fn rendered(pool: &PgPool, id: Uuid, text: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE decision_publications SET rendered = $2, moderation_error = NULL WHERE request_id = $1")
        .bind(id)
        .bind(text)
        .execute(pool)
        .await
        .map(drop)
}

pub async fn moderated(
    pool: &PgPool,
    id: Uuid,
    error: Option<&str>,
    refused: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE decision_publications
         SET moderation_tried_at = CASE WHEN $3 THEN NOW() END, moderation_error = $2,
             moderated_at = CASE WHEN $2::TEXT IS NULL THEN NOW() END
         WHERE request_id = $1",
    )
    .bind(id)
    .bind(error)
    .bind(refused)
    .execute(pool)
    .await
    .map(drop)
}

pub async fn reopen_moderation(pool: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE decision_publications SET moderated_at = NULL, moderation_tried_at = NULL
         WHERE request_id = $1",
    )
    .bind(id)
    .execute(pool)
    .await
    .map(drop)
}

pub async fn scanned(pool: &PgPool, id: Uuid, cursor: Option<u64>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE decision_publications
         SET scan_cursor = COALESCE($2, scan_cursor),
             scanned_at = CASE WHEN $2::TEXT IS NULL THEN NOW() ELSE scanned_at END
         WHERE request_id = $1",
    )
    .bind(id)
    .bind(cursor.map(|id| id.to_string()))
    .execute(pool)
    .await
    .map(drop)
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

pub async fn admit(
    pool: &PgPool,
    request: &RequestRow,
    (actor, message): (u64, u64),
    ordinal: Option<i16>,
    text: &str,
) -> Result<bool, sqlx::Error> {
    let id = request.request_id;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT 1 FROM decision_requests WHERE request_id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let event = Uuid::new_v4();
    let (kind, key, origin) = match ordinal {
        Some(_) => (
            "selection",
            format!("selection:{id}"),
            format!("decision:{event}"),
        ),
        None => (
            "opinion",
            format!("opinion:{message}"),
            format!("decision:{event}:opinion:{message}"),
        ),
    };
    let inserted: i64 = sqlx::query_scalar(
        "WITH admitted AS (
             INSERT INTO decision_input_events
                 (event_id, kind, source_key, origin, requester_agent_id, logical_channel_id,
                  actor_user_id, text_sha256, request_id, option_ordinal, pending_text,
                  source_message_id)
             SELECT $1, $2, $3, $4, r.requester_agent_id, r.target_channel_id, $5, $6,
                    r.request_id, $8, $9, $10
             FROM decision_requests r JOIN decision_publications p USING (request_id)
             WHERE r.request_id = $7 AND r.closed_at IS NULL AND p.state = 'disabled'
               AND NOT EXISTS (SELECT 1 FROM decision_input_events s
                               WHERE s.request_id = $7 AND s.kind = 'selection')
             ON CONFLICT DO NOTHING RETURNING event_id
         ), attempted AS (
             INSERT INTO decision_delivery_attempts (event_id)
             SELECT event_id FROM admitted
             WHERE NOT (SELECT record_only FROM decision_requests WHERE request_id = $7)
         )
         SELECT COUNT(*) FROM admitted",
    )
    .bind(event)
    .bind(kind)
    .bind(key)
    .bind(origin)
    .bind(actor.to_string())
    .bind(hex::encode(Sha256::digest(text.as_bytes())))
    .bind(id)
    .bind(ordinal)
    .bind(text)
    .bind(message.to_string())
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(inserted == 1)
}

pub enum Ending {
    Chosen { key: Option<String>, label: String },
    PostFailed,
    Expired,
    Closed,
}

pub async fn end_if_decided(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<Option<Ending>, sqlx::Error> {
    let held: Option<(bool, bool)> = sqlx::query_as(
        "SELECT closed_at IS NOT NULL, COALESCE(expires_at <= clock_timestamp(), FALSE)
         FROM decision_requests WHERE request_id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((closed, due)) = held else {
        return Ok(None);
    };
    let chosen: Option<(Option<String>, String)> = sqlx::query_as(
        "SELECT o.option_key, o.label FROM decision_input_events e
         JOIN decision_options o ON o.request_id = e.request_id AND o.ordinal = e.option_ordinal
         WHERE e.request_id = $1 AND e.kind = 'selection'",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((key, label)) = chosen {
        return Ok(Some(Ending::Chosen { key, label }));
    }
    let post_failed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM decision_publications
                        WHERE request_id = $1 AND state = 'post_failed')",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    let (ending, conclusion) = match (post_failed, due, closed) {
        (true, _, _) => (Ending::PostFailed, "게시하지 못함"),
        (_, true, _) => (Ending::Expired, "기한 만료"),
        (_, _, true) => return Ok(Some(Ending::Closed)),
        _ => return Ok(None),
    };
    sqlx::query(
        "WITH ended AS (
             UPDATE decision_requests SET closed_at = NOW(), uploads = '{}', conclusion = $2
             WHERE request_id = $1 AND closed_at IS NULL RETURNING request_id)
         UPDATE decision_publications SET moderated_at = NULL, moderation_tried_at = NULL
         WHERE request_id IN (SELECT request_id FROM ended)",
    )
    .bind(id)
    .bind(conclusion)
    .execute(&mut **tx)
    .await?;
    Ok(Some(ending))
}
