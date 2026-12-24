use poise::serenity_prelude as discord;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::publication;
use super::runtime::{self, DecisionRuntime};
use crate::db::decisions::{discussion, requests};
use crate::db::postgres::PooledAdvisoryLock;
use crate::services::discord::{Error, decision_forums};
use crate::services::message_outbox::{
    OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx as enqueue_on_tx,
    routine_incident::DECISION_FOLLOWUP,
};

const BODY_LIMIT: usize = 1_800;

type FollowupRow = (Uuid, Uuid, Option<String>, bool);

#[derive(Debug)]
pub(crate) enum Refused {
    NotOwner,
    Conflict(&'static str),
    Invalid(&'static str),
    Storage(String),
}

impl<E: std::error::Error> From<E> for Refused {
    fn from(error: E) -> Self {
        Self::Storage(error.to_string())
    }
}

fn digest(body: &str) -> String {
    hex::encode(Sha256::digest(body.as_bytes()))
}

async fn queue(
    tx: &mut Transaction<'_, Postgres>,
    request: Uuid,
    (kind, key): (&str, &str),
    body: &str,
    reference: Option<&str>,
) -> Result<bool, Refused> {
    let held: Option<String> = sqlx::query_scalar(
        "SELECT body_sha256 FROM decision_followups
         WHERE request_id = $1 AND kind = $2 AND idempotency_key = $3",
    )
    .bind(request)
    .bind(kind)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(held) = held {
        return match held == digest(body) {
            true => Ok(false),
            false => Err(Refused::Conflict("idempotency_conflict")),
        };
    }
    let id = Uuid::new_v4();
    let message = OutboxMessage {
        target: &format!("decision:{request}"),
        content: body,
        bot: "provider",
        source: DECISION_FOLLOWUP,
        reason_code: Some(DECISION_FOLLOWUP),
        session_key: Some(&id.to_string()),
    };
    let outbox_id = enqueue_on_tx(tx, message).await?;
    sqlx::query(
        "INSERT INTO decision_followups (followup_id, request_id, kind, idempotency_key,
             body_sha256, reference_message_id, outbox_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(request)
    .bind(kind)
    .bind(key)
    .bind(digest(body))
    .bind(reference)
    .bind(outbox_id)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

fn checked(body: &str) -> Result<&str, Refused> {
    let body = body.trim();
    if body.is_empty() {
        return Err(Refused::Invalid("body_required"));
    }
    if body.encode_utf16().count() > BODY_LIMIT {
        return Err(Refused::Invalid("decision_post_too_long"));
    }
    Ok(body)
}

async fn lock_owned(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    capability_sha256: &str,
) -> Result<(Option<String>, Option<String>), Refused> {
    let held: Option<Option<String>> = sqlx::query_scalar(
        "SELECT conclusion FROM decision_requests
         WHERE request_id = $1 AND capability_sha256 = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(capability_sha256)
    .fetch_optional(&mut **tx)
    .await?;
    let conclusion = held.ok_or(Refused::NotOwner)?;
    let posted: Option<String> = sqlx::query_scalar(
        "SELECT p.state FROM decision_publications p JOIN decision_requests r USING (request_id)
         WHERE p.request_id = $1 AND p.state <> 'post_failed' AND r.forum_deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok((conclusion, posted))
}

pub(crate) async fn reply(
    pool: &PgPool,
    (id, capability_sha256): (Uuid, &str),
    key: Option<&str>,
    body: &str,
) -> Result<bool, Refused> {
    let mut tx = pool.begin().await?;
    let (_, posted) = lock_owned(&mut tx, id, capability_sha256).await?;
    let body = checked(body)?;
    if posted.as_deref() != Some("disabled") {
        return Err(Refused::Conflict("decision_not_published"));
    }
    let digest = digest(body);
    let key = key
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .unwrap_or(&digest);
    let created = queue(&mut tx, id, ("reply", key), body, None).await?;
    tx.commit().await?;
    Ok(created)
}

pub(crate) async fn close(
    pool: &PgPool,
    (id, capability_sha256): (Uuid, &str),
    conclusion: &str,
) -> Result<bool, Refused> {
    let mut tx = pool.begin().await?;
    let (held, posted) = lock_owned(&mut tx, id, capability_sha256).await?;
    let conclusion = checked(conclusion)?;
    if let Some(held) = held {
        return match held == conclusion {
            true => Ok(false),
            false => Err(Refused::Conflict("decision_already_closed")),
        };
    }
    sqlx::query(
        "UPDATE decision_requests SET closed_at = NOW(), uploads = '{}', conclusion = $2 WHERE request_id = $1",
    )
    .bind(id)
    .bind(conclusion)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "WITH ended AS (
             UPDATE decision_delivery_attempts a
             SET state = 'closing', detail = 'request_closed', updated_at = NOW()
             FROM decision_input_events e
             WHERE e.event_id = a.event_id AND e.request_id = $1
               AND a.state IN ('not_started', 'resolving', 'normal_wait', 'normalizing')
             RETURNING a.event_id
         )
         UPDATE decision_input_events e SET pending_text = NULL
         FROM ended WHERE e.event_id = ended.event_id",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if posted.is_some() {
        let body = format!("결론: {conclusion}");
        queue(&mut tx, id, ("conclusion", "close"), &body, None).await?;
    }
    sqlx::query(
        "UPDATE decision_publications SET moderated_at = NULL, moderation_tried_at = NULL
         WHERE request_id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    runtime::wake();
    Ok(true)
}

pub(super) async fn notify_settled(pool: &PgPool, id: Uuid) -> Result<(), Error> {
    let settled: Vec<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT COALESCE(e.source_message_id, e.event_id::TEXT), e.source_message_id, a.state
         FROM decision_input_events e
         JOIN decision_delivery_attempts a USING (event_id)
         WHERE e.request_id = $1 AND e.kind = 'opinion'
           AND a.state IN ('delivered', 'failed', 'unknown_closed')
           AND a.detail IS DISTINCT FROM 'request_closed'
           AND NOT EXISTS (SELECT 1 FROM decision_followups f
                           WHERE f.request_id = $1 AND f.kind = 'notice'
                             AND f.idempotency_key =
                                 COALESCE(e.source_message_id, e.event_id::TEXT))",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    for (key, message, state) in settled {
        let body = match state.as_str() {
            "delivered" => "의견 전달됨",
            "failed" => "의견을 전달하지 못함 · 다시 남겨 주세요",
            _ => "의견 전달 여부 확인 불가",
        };
        let mut tx = pool.begin().await?;
        let notice = ("notice", key.as_str());
        (queue(&mut tx, id, notice, body, message.as_deref()).await)
            .map_err(|error| format!("decision notice: {error:?}"))?;
        tx.commit().await?;
    }
    Ok(())
}

pub(super) async fn unconfirmed(pool: &PgPool, id: Uuid) -> Result<Vec<(Uuid, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT f.followup_id, f.outbox_id FROM decision_followups f
         JOIN message_outbox o ON o.id = f.outbox_id
         WHERE f.request_id = $1 AND o.transport_state IN ('posting', 'unknown')",
    )
    .bind(id)
    .fetch_all(pool)
    .await
}

pub(super) async fn confirm(
    pool: &PgPool,
    posted: &[(Uuid, i64)],
    message: &discord::Message,
) -> Result<(), sqlx::Error> {
    let ours = |(id, _): &&(Uuid, i64)| message.content.ends_with(&footer(*id));
    let Some((_, outbox_id)) = posted.iter().find(ours).filter(|_| message.author.bot) else {
        return Ok(());
    };
    let message_id = message.id.to_string();
    crate::services::message_outbox::routine_incident::confirm(pool, *outbox_id, &message_id).await
}

fn footer(id: Uuid) -> String {
    format!("-# {id}")
}

pub(crate) async fn send(
    registry: &dyn DecisionRuntime,
    pool: &PgPool,
    outbox_id: i64,
    body: &str,
) -> (String, String) {
    let found: Result<Option<FollowupRow>, _> = sqlx::query_as(
        "SELECT request_id, followup_id, reference_message_id, kind <> 'notice'
         FROM decision_followups WHERE outbox_id = $1",
    )
    .bind(outbox_id)
    .fetch_optional(pool)
    .await;
    let deferred = |error: String| ("409 Conflict".to_string(), error);
    let (request, followup, reference, pings) = match found {
        Ok(Some(found)) => found,
        Ok(None) => {
            return (
                "422 Unprocessable Entity".into(),
                "no decision followup".into(),
            );
        }
        Err(error) => return deferred(error.to_string()),
    };
    let lock = match PooledAdvisoryLock::acquire(pool, runtime::LOCK, &request.to_string()).await {
        Ok(lock) => lock,
        Err(error) => return deferred(error.to_string()),
    };
    let sent = post(
        registry,
        pool,
        (request, followup),
        (reference, pings),
        body,
    )
    .await;
    if let Err(error) = lock.unlock().await {
        tracing::warn!(%error, "decision lock release failed; the session end frees it");
    }
    runtime::wake();
    match sent {
        Ok(message) => {
            let receipt = serde_json::json!({"ok": true, "message_id": message.id.to_string()});
            ("200 OK".into(), receipt.to_string())
        }
        Err(Post::Deleted) => ("404 Not Found".into(), "Discord 결정 글 삭제".into()),
        Err(Post::NotSent(error)) => deferred(error.to_string()),
        Err(Post::Answered(error)) => match decision_forums::status(&error) {
            Some(400 | 401 | 403 | 404) => ("403 Forbidden".into(), error.to_string()),
            _ => ("502 Bad Gateway".into(), error.to_string()),
        },
    }
}

enum Post {
    Deleted,
    NotSent(Error),
    Answered(discord::Error),
}

impl<E: Into<Error>> From<E> for Post {
    fn from(error: E) -> Self {
        Self::NotSent(error.into())
    }
}

async fn post(
    registry: &dyn DecisionRuntime,
    pool: &PgPool,
    (request, followup): (Uuid, Uuid),
    (reference, pings): (Option<String>, bool),
    body: &str,
) -> Result<discord::Message, Post> {
    let request = requests::load(pool, request)
        .await?
        .ok_or("decision request unavailable")?;
    if request.post_deleted {
        return Err(Post::Deleted);
    }
    let (logical, provider) = runtime::binding(pool, &request).await?;
    let shared = registry.bound(logical, &provider).await?;
    let ctx = shared
        .http
        .cached_serenity_ctx
        .get()
        .ok_or("decision bot unavailable")?;
    let recipient = (publication::Audience::of(&shared, &request).await)
        .ok_or("decision owner unavailable")?
        .recipient;
    if request.lifecycle == requests::Lifecycle::Closed {
        discussion::reopen_moderation(pool, request.request_id).await?;
    }
    let thread = publication::open_thread(registry, &ctx.http, &request).await?;
    let footer = footer(followup);
    let reply_to = match reference {
        Some(_) => Some(publication::parsed(&reference)?),
        None => None,
    };
    let (text, pinged) = match pings {
        true => (format!("<@{recipient}> {body}\n{footer}"), Some(recipient)),
        false => (format!("{body}\n{footer}"), None),
    };
    crate::services::discord::http::send_channel_message_pinging_only(
        &ctx.http, thread, &text, reply_to, pinged,
    )
    .await
    .map_err(Post::Answered)
}
