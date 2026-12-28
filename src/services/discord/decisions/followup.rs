use poise::serenity_prelude as discord;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::runtime::{self, DecisionRuntime};
use super::{publication, requester};
use crate::db::decisions::{discussion, requests};
use crate::db::postgres::PooledAdvisoryLock;
use crate::services::discord::{Error, decision_forums};
use crate::services::message_outbox::{
    OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx as enqueue_on_tx,
    routine_incident::DECISION_FOLLOWUP,
};

const BODY_LIMIT: usize = 1_800;
const UNANSWERED: (&str, &str) = ("notice", "unanswered-1");
const UNANSWERED_BODY: &str = "아직 답이 없는 질문입니다 · 위 선택지에서 골라 주세요";
const FILES_DROPPED_BODY: &str = "파일은 전달되지 않습니다";
const UNANSWERED_AFTER_MINUTES: i32 = 60;
const UNANSWERED_WITHIN_MINUTES: i32 = 24 * 60;

#[derive(sqlx::FromRow)]
struct FollowupRow {
    request_id: Uuid,
    followup_id: Uuid,
    reference_message_id: Option<String>,
    kind: String,
    idempotency_key: String,
    body_sha256: String,
}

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
    close_locked(tx, id, conclusion, posted.is_some()).await
}

const RESULT: (&str, &str) = ("conclusion", "result");
const RESULT_DUE: (&str, &str) = ("notice", "result-overdue-1");

pub(crate) async fn result(
    pool: &PgPool,
    (id, capability_sha256): (Uuid, &str),
    body: &str,
) -> Result<bool, Refused> {
    let mut tx = pool.begin().await?;
    let (held, posted) = lock_owned(&mut tx, id, capability_sha256).await?;
    if body.chars().any(char::is_control) || body.contains(['\u{2028}', '\u{2029}']) {
        return Err(Refused::Invalid("decision_result_one_line"));
    }
    let body = checked(body)?;
    let selected: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM decision_requests r JOIN decision_input_events e USING (request_id)
             LEFT JOIN decision_delivery_attempts a USING (event_id)
             WHERE r.request_id = $1 AND e.kind = 'selection'
               AND e.requester_agent_id=r.requester_agent_id AND e.logical_channel_id=r.target_channel_id
               AND cardinality(e.option_ordinals)>0
               AND (r.record_only OR a.state = 'delivered')
         ) AND NOT EXISTS (
             SELECT 1 FROM decision_input_events e JOIN decision_requests r USING (request_id)
             LEFT JOIN decision_delivery_attempts a USING (event_id)
             WHERE e.request_id = $1
               AND (a.state NOT IN ('delivered', 'failed', 'unknown_closed')
                    OR a.state IS NULL AND NOT r.record_only)
         )",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if !selected {
        return Err(Refused::Conflict("decision_selection_unsettled"));
    }
    let line = format!("이렇게 처리했어요: {body}");
    if let Some(held) = held {
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT body_sha256 FROM decision_followups WHERE request_id = $1
             AND kind = $2 AND idempotency_key = $3",
        )
        .bind(id)
        .bind(RESULT.0)
        .bind(RESULT.1)
        .fetch_optional(&mut *tx)
        .await?;
        return if held == body && stored.as_deref() == Some(digest(&line).as_str()) {
            Ok(false)
        } else {
            Err(Refused::Conflict("decision_already_closed"))
        };
    }
    if posted.as_deref() != Some("disabled") {
        return Err(Refused::Conflict("decision_not_published"));
    }
    queue(&mut tx, id, RESULT, &line, None).await?;
    mark_closed(&mut tx, id, body).await?;
    finish(tx, id).await
}

pub(crate) async fn close_locked(
    mut tx: Transaction<'_, Postgres>,
    id: Uuid,
    conclusion: &str,
    posted: bool,
) -> Result<bool, Refused> {
    mark_closed(&mut tx, id, conclusion).await?;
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
    if posted {
        let body = format!("결론: {conclusion}");
        queue(&mut tx, id, ("conclusion", "close"), &body, None).await?;
    }
    finish(tx, id).await
}

async fn mark_closed(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    conclusion: &str,
) -> Result<(), Refused> {
    sqlx::query(
        "UPDATE decision_requests SET closed_at = NOW(), uploads = '{}', conclusion = $2 WHERE request_id = $1",
    )
    .bind(id)
    .bind(conclusion)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn finish(mut tx: Transaction<'_, Postgres>, id: Uuid) -> Result<bool, Refused> {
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

pub(super) async fn notify_files_dropped(
    pool: &PgPool,
    id: Uuid,
    message: discord::MessageId,
) -> Result<(), Error> {
    let (key, reference) = (format!("files-{message}"), message.to_string());
    let mut tx = pool.begin().await?;
    let notice = ("notice", key.as_str());
    (queue(&mut tx, id, notice, FILES_DROPPED_BODY, Some(&reference)).await)
        .map_err(|error| format!("decision notice: {error:?}"))?;
    Ok(tx.commit().await?)
}

async fn lock_unanswered(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query("SELECT 1 FROM decision_requests WHERE request_id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM decision_requests r
          WHERE r.request_id = $1 AND NOT r.record_only AND r.closed_at IS NULL
            AND COALESCE(r.expires_at > clock_timestamp(), TRUE)
            AND NOT EXISTS (SELECT 1 FROM decision_input_events e
                             WHERE e.request_id = r.request_id))",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
}

pub(super) async fn remind_unanswered(pool: &PgPool, id: Uuid) -> Result<bool, Error> {
    let mut tx = pool.begin().await?;
    let due: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM decision_publications
          WHERE request_id = $1 AND state = 'disabled'
            AND started_at BETWEEN NOW() - make_interval(mins => $2)
                               AND NOW() - make_interval(mins => $3))",
    )
    .bind(id)
    .bind(UNANSWERED_WITHIN_MINUTES)
    .bind(UNANSWERED_AFTER_MINUTES)
    .fetch_one(&mut *tx)
    .await?;
    if !due || !lock_unanswered(&mut tx, id).await? {
        return Ok(false);
    }
    let created = queue(&mut tx, id, UNANSWERED, UNANSWERED_BODY, None)
        .await
        .map_err(|error| format!("decision reminder: {error:?}"))?;
    tx.commit().await?;
    Ok(created)
}

pub(super) async fn remind_result(pool: &PgPool, id: Uuid) -> Result<bool, Error> {
    let mut tx = pool.begin().await?;
    if !discussion::lock_result_due(&mut tx, id).await? {
        return Ok(false);
    }
    let body = format!("하루가 지난 결정 {id}의 처리 결과가 아직 없어요.");
    let created = queue(&mut tx, id, RESULT_DUE, &body, None)
        .await
        .map_err(|error| format!("decision result reminder: {error:?}"))?;
    tx.commit().await?;
    Ok(created)
}

pub(super) async fn unconfirmed(pool: &PgPool, id: Uuid) -> Result<Vec<(Uuid, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT f.followup_id, f.outbox_id FROM decision_followups f
         JOIN message_outbox o ON o.id = f.outbox_id
         WHERE f.request_id = $1 AND o.transport_state IN ('posting', 'unknown')
           AND NOT (f.kind = $2 AND f.idempotency_key = $3)",
    )
    .bind(id)
    .bind(RESULT_DUE.0)
    .bind(RESULT_DUE.1)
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
        "SELECT request_id, followup_id, reference_message_id, kind, idempotency_key, body_sha256
         FROM decision_followups WHERE outbox_id = $1",
    )
    .bind(outbox_id)
    .fetch_optional(pool)
    .await;
    let deferred = |error: String| ("409 Conflict".to_string(), error);
    let row = match found {
        Ok(Some(found)) => found,
        Ok(None) => {
            return (
                "422 Unprocessable Entity".into(),
                "no decision followup".into(),
            );
        }
        Err(error) => return deferred(error.to_string()),
    };
    let lock =
        match PooledAdvisoryLock::acquire(pool, runtime::LOCK, &row.request_id.to_string()).await {
            Ok(lock) => lock,
            Err(error) => return deferred(error.to_string()),
        };
    let sent = post(registry, pool, row, body).await;
    if let Err(error) = lock.unlock().await {
        tracing::warn!(%error, "decision lock release failed; the session end frees it");
    }
    runtime::wake();
    match sent {
        Ok(receipt) => ("200 OK".into(), receipt.to_string()),
        Err(Post::Unconfirmed(error)) => ("502 Bad Gateway".into(), error.to_string()),
        Err(Post::Deleted) => ("404 Not Found".into(), "Discord 결정 글 삭제".into()),
        Err(Post::NotSent(error)) => deferred(error.to_string()),
        Err(Post::Answered) => (
            "422 Unprocessable Entity".into(),
            "decision already answered".into(),
        ),
        Err(Post::Replied(error)) => match decision_forums::status(&error) {
            Some(400 | 401 | 403 | 404) => ("403 Forbidden".into(), error.to_string()),
            _ => ("502 Bad Gateway".into(), error.to_string()),
        },
    }
}

enum Post {
    Deleted,
    NotSent(Error),
    Answered,
    Replied(discord::Error),
    Unconfirmed(Error),
}

impl<E: Into<Error>> From<E> for Post {
    fn from(error: E) -> Self {
        Self::NotSent(error.into())
    }
}

async fn post(
    registry: &dyn DecisionRuntime,
    pool: &PgPool,
    row: FollowupRow,
    body: &str,
) -> Result<serde_json::Value, Post> {
    let kind = (row.kind.as_str(), row.idempotency_key.as_str());
    let (reminds, result, overdue) = (kind == UNANSWERED, kind == RESULT, kind == RESULT_DUE);
    let pings = kind.0 != "notice" && !result;
    let followup = row.followup_id;
    let request = requests::load(pool, row.request_id)
        .await?
        .ok_or("decision request unavailable")?;
    if request.post_deleted {
        return Err(Post::Deleted);
    }
    let route = if overdue {
        Some(requester::route(pool, &request).await?)
    } else {
        None
    };
    let (logical, provider) = match &route {
        Some(route) => (route.parent, route.provider.clone()),
        None => runtime::binding(pool, &request).await?,
    };
    let shared = registry.bound(logical, &provider).await?;
    let ctx = shared.http.cached_serenity_ctx.get();
    let ctx = ctx.ok_or("decision bot unavailable")?;
    if (result || overdue) && row.body_sha256 != digest(body) {
        return Err(Post::NotSent("decision followup body changed".into()));
    }
    if (result || overdue)
        && (ctx.http.application_id().is_none()
            || request.provider_bot_id.as_deref()
                != Some(ctx.cache.current_user().id.to_string().as_str())
            || request.provider_application_id.as_deref()
                != ctx
                    .http
                    .application_id()
                    .map(|id| id.to_string())
                    .as_deref())
    {
        return Err(Post::NotSent("decision provider identity changed".into()));
    }
    if (result || overdue)
        && let Some(recipient) = request.recipient.as_deref()
        && !publication::may_receive(&shared, recipient).await
    {
        return Err(Post::NotSent("decision recipient no longer allowed".into()));
    }
    let audience = publication::Audience::of(&shared, &request)
        .await
        .ok_or("decision owner unavailable")?;
    let current = publication::read_thread(&ctx.http, &request).await?;
    let receipt = |message: discord::Message| serde_json::json!({"ok": true, "message_id":message.id.to_string()});
    if let Some(route) = route {
        if shared.restart.input_grants.stopped()
            || crate::db::global_stop::current(pool).await?.is_some()
        {
            return Err(Post::NotSent("decision input stopped".into()));
        }
        let id = request.request_id;
        let read = |id| (shared.runtime_ports.channel)(&shared.http, discord::ChannelId::new(id));
        let notice = route
            .notice(
                pool,
                read,
                &shared.token_hash,
                current.guild_id.get(),
                id,
                body,
            )
            .await?;
        let mut reservation = pool.begin().await?;
        if !discussion::lock_result_due(&mut reservation, id).await? {
            return Err(Post::Answered);
        }
        if let Some(turn) = notice {
            let turn_id = registry.remind(turn).await.map_err(Post::Unconfirmed)?;
            return Ok(serde_json::json!({"ok":true,"turn_id":turn_id}));
        }
        let text = format!("{body}\n{}", footer(followup));
        return crate::services::discord::http::send_channel_message_pinging_only(
            &ctx.http, logical, &text, None, None,
        )
        .await
        .map(receipt)
        .map_err(Post::Replied);
    }
    let pinged = ((pings || reminds) && publication::can_ping(&ctx.http, &request).await)
        .then_some(audience.recipient);
    let mut reservation;
    if reminds {
        reservation = pool.begin().await?;
        if !lock_unanswered(&mut reservation, request.request_id).await? {
            return Err(Post::Answered);
        }
    } else if request.lifecycle == requests::Lifecycle::Closed {
        discussion::reopen_moderation(pool, request.request_id).await?;
    }
    let thread = publication::open_thread(registry, current).await?;
    let reply_to = row
        .reference_message_id
        .as_deref()
        .map(str::parse)
        .transpose()?;
    let prefix = publication::mention(pinged);
    let text = format!("{prefix}{body}\n{}", footer(followup));
    crate::services::discord::http::send_channel_message_pinging_only(
        &ctx.http, thread, &text, reply_to, pinged,
    )
    .await
    .map(receipt)
    .map_err(Post::Replied)
}
