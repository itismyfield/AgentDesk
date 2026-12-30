use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::requests::RequestRow;

pub const RESULT_ORIGIN: &str = "decision-result:";

macro_rules! settled_selection {
    ($when:literal) => {
        concat!("EXISTS (
             SELECT 1 FROM decision_input_events e
             WHERE e.request_id = r.request_id AND e.kind = 'selection'
               AND e.requester_agent_id=r.requester_agent_id AND e.logical_channel_id=r.target_channel_id ",
               $when,
        ") AND NOT EXISTS (
             SELECT 1 FROM decision_input_events i LEFT JOIN decision_delivery_attempts a USING (event_id)
             WHERE i.request_id = r.request_id
               AND (a.state NOT IN ('delivered', 'failed', 'unknown_closed')
                    OR a.state IS NULL AND NOT r.record_only)
         )")
    };
}

pub async fn result_ready(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "SELECT ",
        settled_selection!(""),
        " FROM decision_requests r WHERE r.request_id=$1"
    ))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
}

macro_rules! result_due {
    () => {
        concat!(
            "r.closed_at IS NULL AND r.forum_deleted_at IS NULL AND p.state = 'disabled' AND ",
            settled_selection!(
                "AND e.created_at <= NOW() - INTERVAL '24 hours'
                  AND e.created_at > (SELECT value::timestamptz FROM kv_meta
                                      WHERE key='decision_result_notices_since')"
            )
        )
    };
}

#[derive(sqlx::FromRow)]
pub struct Requester {
    pub project: Option<String>,
    pub channel: Option<String>,
}

pub async fn requester(pool: &PgPool, id: Uuid) -> Result<Requester, sqlx::Error> {
    sqlx::query_as(
        "SELECT COALESCE(i.project_id, review.project_id) AS project,
                CASE WHEN d.stage_run_id IS NOT NULL THEN r.evidence #>> '{limit_review,thread}'
                     WHEN review.project_id IS NOT NULL THEN review.payload->>'thread'
                     ELSE d.target_channel_id END AS channel
         FROM decision_requests d LEFT JOIN stage_runs r ON r.id=d.stage_run_id
         LEFT JOIN project_items i ON i.uid=r.item_uid
         LEFT JOIN LATERAL (
             SELECT e.project_id, e.payload FROM project_events e
             WHERE d.record_only AND d.stage_run_id IS NULL AND e.kind IN ('rule_answer','goal_asked')
               AND e.actor=d.requester_agent_id AND e.payload->>'request'=d.request_id::text
             ORDER BY e.seq DESC LIMIT 1
         ) review ON true WHERE d.request_id=$1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
}

pub async fn live_session(
    pool: &PgPool,
    id: Uuid,
    channel: u64,
    provider: &str,
    bot: &str,
) -> Result<Option<i64>, sqlx::Error> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT s.id FROM sessions s JOIN decision_requests r ON r.requester_agent_id=s.agent_id
         WHERE r.request_id=$1 AND s.provider=$3 AND s.created_at <= r.created_at
           AND s.identity_kind='discord_channel' AND s.discord_token_hash=$4
           AND COALESCE(NULLIF(s.thread_channel_id,''),s.channel_id)=$2
           AND s.closed_at IS NULL AND s.status NOT IN ('disconnected','aborted')
           AND (s.hosted_execution IS NULL OR s.hosted_execution->>'state'='bound')
         LIMIT 2",
    )
    .bind(id)
    .bind(channel.to_string())
    .bind(provider)
    .bind(bot)
    .fetch_all(pool)
    .await?;
    Ok(match ids.as_slice() {
        [id] => Some(*id),
        _ => None,
    })
}

pub async fn lock_result_due(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<bool, sqlx::Error> {
    lock_request(tx, id).await?;
    result_due(&mut **tx, id).await
}

pub async fn result_due<'e>(db: impl sqlx::PgExecutor<'e>, id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM decision_requests r
         JOIN decision_publications p USING (request_id) WHERE r.request_id = $1 AND ",
        result_due!(),
        ")"
    ))
    .bind(id)
    .fetch_one(db)
    .await
}

pub async fn live_requests(pool: &PgPool, bot: u64, app: u64) -> Result<Vec<Uuid>, sqlx::Error> {
    crate::db::postgres::shared_config::seed_decision_notices(pool).await?;
    sqlx::query_scalar(concat!(
        "SELECT r.request_id FROM decision_requests r
         LEFT JOIN decision_publications p USING (request_id)
         WHERE (p.request_id IS NULL AND r.closed_at IS NULL)
            OR (p.provider_bot_id = $1 AND p.provider_application_id = $2 AND (
                p.state = 'posting'
                OR (p.state = 'disabled' AND p.moderated_at IS NULL AND r.forum_deleted_at IS NULL)
                OR EXISTS (SELECT 1 FROM decision_input_events e
                           JOIN decision_delivery_attempts a USING (event_id)
                           WHERE e.request_id = r.request_id
                             AND (a.state NOT IN ('delivered', 'failed', 'unknown_closed')
                                  OR (r.forum_deleted_at IS NULL AND e.kind = 'opinion'
                                      AND a.detail IS DISTINCT FROM 'request_closed'
                                      AND NOT EXISTS (SELECT 1 FROM decision_followups f
                                                      WHERE f.request_id = r.request_id
                                                        AND f.kind = 'notice'
                                                        AND f.idempotency_key =
                                                            COALESCE(e.source_message_id, e.event_id::TEXT)))))
                OR EXISTS (SELECT 1 FROM decision_followups f
                           JOIN message_outbox o ON o.id = f.outbox_id
                           WHERE f.request_id = r.request_id
                             AND r.forum_deleted_at IS NULL AND o.transport_state IN ('posting', 'unknown')
                             AND NOT (f.kind = 'notice' AND f.idempotency_key = 'result-overdue-1')
                             AND f.created_at > NOW() - INTERVAL '1 day')
                OR (", result_due!(), "
                    AND NOT EXISTS (SELECT 1 FROM decision_followups f
                                    WHERE f.request_id = r.request_id AND f.kind = 'notice'
                                      AND f.idempotency_key = 'result-overdue-1'))))
         ORDER BY r.created_at",
    ))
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

pub async fn draft(pool: &PgPool, id: Uuid, picks: &[i16]) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE decision_publications SET draft = $2 WHERE request_id = $1")
        .bind(id)
        .bind(picks)
        .execute(pool)
        .await
        .map(drop)
}

pub async fn moderated(
    pool: &PgPool,
    id: Uuid,
    error: Option<&str>,
    refused: bool,
    showed_scores: bool,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE decision_publications
         SET moderation_tried_at = CASE WHEN $3 THEN NOW() END, moderation_error = $2,
             moderated_at = CASE WHEN $2::TEXT IS NULL THEN NOW() END
         WHERE request_id = $1",
    )
    .bind(id)
    .bind(error)
    .bind(refused)
    .execute(&mut *tx)
    .await?;
    if error.is_none() && !showed_scores {
        sqlx::query(
            "UPDATE decision_publications SET moderated_at = NULL WHERE request_id = $1
             AND EXISTS (SELECT 1 FROM decision_options WHERE request_id = $1
                         AND recommendation_percent IS NOT NULL)",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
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

async fn lock_request(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1 FROM decision_requests WHERE request_id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut **tx)
        .await
        .map(drop)
}

pub async fn close_deleted_post(pool: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    lock_request(&mut tx, id).await?;
    sqlx::query(
        "WITH choice AS (SELECT EXISTS (SELECT 1 FROM decision_input_events
             WHERE request_id = $1 AND kind = 'selection') AS selected)
         UPDATE decision_requests SET forum_deleted_at = NOW(),
             closed_at = COALESCE(closed_at, CASE WHEN NOT selected THEN NOW() END),
             conclusion = COALESCE(conclusion, CASE WHEN NOT selected THEN 'Discord 결정 글 삭제' END)
         FROM choice WHERE request_id = $1 AND forum_deleted_at IS NULL",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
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

#[derive(Clone, Copy, Debug)]
pub enum Source {
    Discord(u64),
    Button(u64),
    Dashboard { idempotency_key: Option<Uuid> },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Recorded(Uuid),
    Repeated { event_id: Uuid, same_text: bool },
    AlreadySelected(Vec<i16>),
    Closed,
    NotPublished,
}

pub async fn admit(
    pool: &PgPool,
    request: &RequestRow,
    (actor, source): (u64, Source),
    picks: Option<&[i16]>,
    text: &str,
) -> Result<Admission, sqlx::Error> {
    let id = request.request_id;
    let voice = !request.multiple
        && !request.record_only
        && request.work_digest.is_none()
        && request.request_ref.starts_with("voice-")
        && matches!(&request.options[..], [yes, no]
            if yes.key.as_deref() == Some("voice_approve") && yes.label == "승인"
            && no.key.as_deref() == Some("voice_decline") && no.label == "거절");
    let (event, text) = match (voice, picks) {
        (true, Some([1])) => (id, request.context.as_str()),
        (true, None) => return Ok(Admission::Closed),
        _ => (Uuid::new_v4(), text),
    };
    let digest = hex::encode(Sha256::digest(text.as_bytes()));
    let (name, message) = match source {
        Source::Discord(message) | Source::Button(message) => {
            ("discord", Some(message.to_string()))
        }
        Source::Dashboard { .. } => ("dashboard", None),
    };
    let (kind, key, origin) = match (picks, source) {
        (Some(_), _) => (
            "selection",
            format!("selection:{id}"),
            format!("decision:{event}"),
        ),
        (None, Source::Button(_)) => return Ok(Admission::Closed),
        (None, Source::Discord(message)) => (
            "opinion",
            format!("opinion:{message}"),
            format!("decision:{event}:opinion:{message}"),
        ),
        (None, Source::Dashboard { idempotency_key }) => (
            "opinion",
            format!("opinion:{id}:{}", idempotency_key.unwrap_or(event)),
            format!("decision:{event}"),
        ),
    };
    let mut tx = pool.begin().await?;
    lock_request(&mut tx, id).await?;
    let (selected, closed, published): (Option<Vec<i16>>, bool, bool) = sqlx::query_as(
        "SELECT (SELECT s.option_ordinals FROM decision_input_events s
                        WHERE s.request_id = r.request_id AND s.kind = 'selection'),
                r.closed_at IS NOT NULL, COALESCE(p.state = 'disabled', FALSE)
         FROM decision_requests r LEFT JOIN decision_publications p USING (request_id)
         WHERE r.request_id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let seen: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT event_id, text_sha256 FROM decision_input_events
         WHERE kind = 'opinion' AND (source_key = $1 OR source_message_id = $2)",
    )
    .bind(&key)
    .bind(&message)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((event_id, held)) = seen {
        let same_text = held == digest;
        return Ok(Admission::Repeated {
            event_id,
            same_text,
        });
    }
    if let Some(held) = selected {
        return Ok(Admission::AlreadySelected(held));
    }
    if closed {
        return Ok(Admission::Closed);
    }
    if !published {
        return Ok(Admission::NotPublished);
    }
    if request.work_digest.is_some()
        && (!matches!(source, Source::Button(_))
            || !super::work::choose(&mut tx, request, picks, text).await?)
    {
        return Ok(Admission::Closed);
    }
    if (voice || request.work_digest.is_some()) && picks == Some(&[2][..]) {
        sqlx::query("UPDATE decision_requests SET record_only=true,closed_at=now(),conclusion='거절' WHERE request_id=$1")
            .bind(id).execute(&mut *tx).await?;
    }
    sqlx::query(
        "WITH admitted AS (
             INSERT INTO decision_input_events
                 (event_id, kind, source_key, origin, requester_agent_id, logical_channel_id,
                  actor_user_id, text_sha256, request_id, option_ordinals, pending_text,
                  source_message_id, source)
             SELECT $1, $2, $3, $4, requester_agent_id, target_channel_id, $5, $6, request_id,
                    CASE WHEN $8::SMALLINT[] IS NOT NULL
                         THEN ARRAY(SELECT DISTINCT unnest($8::SMALLINT[]) ORDER BY 1) END,
                    $9, $10, $11
             FROM decision_requests WHERE request_id = $7
             RETURNING event_id
         )
         INSERT INTO decision_delivery_attempts (event_id)
         SELECT event_id FROM admitted
         WHERE NOT (SELECT record_only FROM decision_requests WHERE request_id = $7)",
    )
    .bind(event)
    .bind(kind)
    .bind(key)
    .bind(origin)
    .bind(actor.to_string())
    .bind(digest)
    .bind(id)
    .bind(picks)
    .bind(text)
    .bind(message)
    .bind(name)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Admission::Recorded(event))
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
         JOIN decision_options o ON o.request_id = e.request_id AND o.ordinal = ANY(e.option_ordinals)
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
