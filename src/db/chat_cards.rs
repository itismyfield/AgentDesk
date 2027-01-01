use serde_json::Value;
use sqlx::{Error, PgExecutor, PgPool, Postgres, Transaction};

use crate::db::postgres::shared_config::{Setting, advance_kv_meta_time};
use chrono::{DateTime, Utc};

pub mod app;

pub async fn advance_answer(pool: &PgPool, id: u64, at: DateTime<Utc>) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    let key = id.to_string();
    let cutoff = Setting("answer_cutoff", &key);
    if advance_kv_meta_time(&mut *tx, cutoff, &at.to_rfc3339()).await? {
        let close = sqlx::query(
            "UPDATE discord_chat_cards SET status='closed',revision=revision+(revision>0)::int
            WHERE channel_id=$1 AND card_token LIKE 'a1157e12a1157e12%' AND status='active'
            AND delivery_state IN ('idle','confirmed')
            AND (snapshot#>>'{createSurface,dataModel,start}')::timestamptz<$2",
        );
        close.bind(id as i64).bind(at).execute(&mut *tx).await?;
    }
    tx.commit().await
}

pub async fn show_answer(
    pool: &PgPool,
    token: &str,
    card: Value,
    question: &str,
    after_turn_id: Option<&str>,
) -> Result<bool, Error> {
    let changed = sqlx::query("UPDATE discord_chat_cards SET revision=1,snapshot=$2,question=$3,kind='answer',after_turn_id=$4
            WHERE card_token=$1 AND status='active' AND revision=0
            AND NOT EXISTS(SELECT FROM kv_meta WHERE setting_name='answer_cutoff'
              AND scope_key=channel_id::text AND value::timestamptz>(snapshot#>>'{createSurface,dataModel,start}')::timestamptz)")
        .bind(token).bind(card).bind(question).bind(after_turn_id).execute(pool).await?;
    Ok(changed.rows_affected() == 1)
}

pub async fn expire_answers(pool: &PgPool, provider: &str) -> Result<(), Error> {
    let expire = sqlx::query(
        "UPDATE discord_chat_cards SET status='closed',
                expires_at=now()+interval '24 hours',revision=revision+(revision>0)::int,delivery_state='idle'
                WHERE provider=$1 AND status='active' AND card_token LIKE 'a1157e12a1157e12%'
                AND (expires_at<=now() AND delivery_state IN ('idle','confirmed') OR (revision=0 AND created_at<now()-interval '1 minute'))",
    );
    expire.bind(provider).execute(pool).await.map(drop)
}

pub async fn publish(
    pool: &PgPool,
    token: &str,
    (channel, parent, message): (u64, Option<u64>, u64),
    (agent, provider): (&str, &str),
    snapshot: Value,
) -> Result<bool, Error> {
    keep(
        pool,
        token,
        (channel, parent, message),
        (agent, provider),
        snapshot,
        None,
    )
    .await
}

pub struct Shown {
    pub kind: &'static str,
    pub view: &'static str,
    pub until: Option<DateTime<Utc>>,
}

pub async fn keep(
    pool: &PgPool,
    token: &str,
    (channel, parent, message): (u64, Option<u64>, u64),
    (agent, provider): (&str, &str),
    snapshot: Value,
    shown: Option<Shown>,
) -> Result<bool, Error> {
    keep_fragments(
        pool,
        token,
        (channel, parent, message),
        (agent, provider),
        snapshot,
        shown,
        &[],
    )
    .await
}

pub async fn keep_fragments(
    pool: &PgPool,
    token: &str,
    (channel, parent, message): (u64, Option<u64>, u64),
    (agent, provider): (&str, &str),
    snapshot: Value,
    shown: Option<Shown>,
    fragments: &[i64],
) -> Result<bool, Error> {
    let (kind, until) = shown
        .as_ref()
        .map_or((None, None), |s| (Some(s.kind), s.until));
    let view = shown.as_ref().map_or("card", |s| s.view);
    let inserted = sqlx::query("INSERT INTO discord_chat_cards
        (card_token,channel_id,parent_channel_id,agent_id,provider,card_message_id,snapshot,expires_at,
         kind,answerable_until,discord_view,fragment_message_ids)
        VALUES($1,$2,$3,$4,$5,$6,jsonb_set($7::jsonb,'{createSurface,oneShot}',
            COALESCE($7::jsonb#>'{createSurface,oneShot}','true')),
            CASE WHEN $8::text IS NOT NULL OR $1 LIKE 'a1157e12a1157e12%' THEN COALESCE($9::timestamptz,'9999-01-01')
                 ELSE now()+interval '24 hours' END,$8,$9,$10,$11) ON CONFLICT DO NOTHING")
        .bind(token).bind(channel as i64).bind(parent.map(|id| id as i64))
        .bind(agent).bind(provider).bind(message as i64).bind(&snapshot)
        .bind(kind).bind(until).bind(view).bind(fragments).execute(pool).await?;
    if inserted.rows_affected() == 1 || !token.starts_with("a1157e12a1157e12") {
        return Ok(inserted.rows_affected() == 1);
    }
    let retry = sqlx::query("UPDATE discord_chat_cards SET snapshot=$2
            WHERE card_token=$1 AND revision=0 AND status='active' AND expires_at>now()
            AND channel_id=$3 AND agent_id=$4 AND provider=$5 AND card_message_id=$6
            AND snapshot#>>'{createSurface,dataModel,observer}' IS DISTINCT FROM $2::jsonb#>>'{createSurface,dataModel,observer}'")
        .bind(token).bind(snapshot).bind(channel as i64).bind(agent).bind(provider)
        .bind(message as i64).execute(pool).await?;
    Ok(retry.rows_affected() == 1)
}

#[derive(sqlx::FromRow)]
pub struct Card {
    pub automatic: bool,
    pub restored_notice: Option<String>,
    pub agent_id: String,
    pub channel_id: i64,
    pub card_message_id: i64,
    pub revision: i64,
    pub displayed_revision: i64,
    pub snapshot: Value,
    pub closed: bool,
    pub pending: Option<Value>,
    pub delivery_state: String,
    pub pressed: i32,
    pub refused: Option<String>,
    pub app: bool,
    pub discord_view: String,
}

pub async fn press(
    pool: &PgPool,
    token: &str,
    (channel, message, user): (i64, i64, i64),
    provider: &str,
    (revision, request): (i64, Option<&str>),
    snapshot: Value,
    payload: Option<Value>,
) -> Result<bool, Error> {
    let won = sqlx::query(
        "UPDATE discord_chat_cards SET revision=revision+1,snapshot=$6,
        original_snapshot=COALESCE(original_snapshot,snapshot),answer_request=$9,
        answered_by=CASE WHEN $9::text IS NULL THEN 'discord' ELSE 'app' END,
        pending_origin=$7::jsonb->>'origin_id',pending_user_id=$8,pending_payload=$7::jsonb,
        delivery_state=CASE WHEN $7::jsonb IS NULL THEN 'idle' ELSE 'pending' END,
        expires_at=CASE WHEN kind IS NOT NULL AND $7::jsonb IS NOT NULL THEN '9999-01-01' ELSE expires_at END
        WHERE card_token=$1 AND channel_id=$2 AND card_message_id=$3 AND provider=$4 AND revision=$5
        AND status='active' AND expires_at>clock_timestamp()
        AND (answerable_until IS NULL OR answerable_until>clock_timestamp())
        AND ($7::jsonb->>'auto_continue' IS NULL OR NOT EXISTS (SELECT FROM discord_chat_cards
            WHERE channel_id=$2 AND pending_payload->>'auto_continue'=$7::jsonb->>'auto_continue'))
        AND delivery_state IN ('idle','confirmed')",
    )
    .bind(token)
    .bind(channel)
    .bind(message)
    .bind(provider)
    .bind(revision)
    .bind(snapshot)
    .bind(payload)
    .bind(user)
    .bind(request)
    .execute(pool)
    .await?;
    Ok(won.rows_affected() == 1)
}

pub async fn resent(
    pool: &PgPool,
    channel: u64,
    message: u64,
    token: &str,
) -> Result<Vec<(String, Option<String>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT c.delivery_state,o.admitted_turn_id FROM discord_chat_cards c
         LEFT JOIN imsg_reply_obligations o ON o.origin_id=c.pending_origin
         WHERE c.channel_id=$1 AND (c.card_token=$3 OR c.snapshot#>>'{createSurface,dataModel,source}'=$2)
         AND c.pending_origin IS NOT NULL
         AND (c.expires_at>clock_timestamp() OR c.delivery_state='confirmed')",
    )
    .bind(channel as i64)
    .bind(message.to_string())
    .bind(token)
    .fetch_all(pool)
    .await
}

pub async fn claim_pending(db: impl PgExecutor<'_>, local: &str, body: &Value) -> bool {
    let claim = sqlx::query("UPDATE discord_chat_cards SET delivery_state='unknown'
          WHERE card_token=split_part($1,':',2) AND pending_origin=$1 AND pending_payload=$3 AND delivery_state='pending' AND status='active'
          AND expires_at>clock_timestamp() AND NOT EXISTS (SELECT FROM intake_session_owners o WHERE o.provider=discord_chat_cards.provider
          AND o.raw_channel_id=discord_chat_cards.channel_id::text AND o.status='active' AND o.owner_instance_id<>$2)")
        .bind(body["origin_id"].as_str()).bind(local).bind(body);
    let updated = claim.execute(db).await;
    updated.is_ok_and(|r| r.rows_affected() == 1)
}

pub async fn settle(
    pool: &PgPool,
    origin: Option<&str>,
    previous: &str,
    state: &str,
    closed: bool,
    refusal: Option<Value>,
) -> Result<(), Error> {
    sqlx::query(
        "WITH next AS (
            SELECT card_token,CASE WHEN $3='idle' AND EXISTS(
                SELECT 1 FROM imsg_reply_obligations WHERE origin_id=pending_origin
                AND admission!='refused') THEN 'unknown' ELSE $3 END AS state
            FROM discord_chat_cards WHERE card_token=split_part($1,':',2)
            AND pending_origin=$1 AND delivery_state=$2
        )
        UPDATE discord_chat_cards c SET delivery_state=next.state,
            status=CASE WHEN next.state IN ('pending','unknown') THEN c.status
                WHEN $4 OR c.status='closed' OR c.answerable_until<=now() OR
                c.card_token LIKE 'a1157e12a1157e12%' AND EXISTS(
                SELECT FROM kv_meta WHERE setting_name='answer_cutoff' AND scope_key=c.channel_id::text
                AND value::timestamptz>(c.snapshot#>>'{createSurface,dataModel,start}')::timestamptz)
                THEN 'closed' ELSE 'active' END,
            expires_at=CASE WHEN next.state IN ('idle','confirmed') AND c.answerable_until IS NOT NULL
                THEN CASE WHEN c.answerable_until>now() THEN c.answerable_until ELSE now()+interval '24 hours' END
                ELSE c.expires_at END,
            displayed_revision=LEAST(c.displayed_revision,c.revision-1),
            pending_payload=CASE WHEN next.state='idle' THEN COALESCE($5,c.pending_payload) ELSE c.pending_payload END
            FROM next WHERE c.card_token=next.card_token AND c.pending_origin=$1 AND c.delivery_state=$2",
    )
    .bind(origin)
    .bind(previous)
    .bind(state)
    .bind(closed)
    .bind(refusal)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn withdraw_continuation(
    pool: &PgPool,
    channel: u64,
) -> Result<(bool, Vec<String>), Error> {
    sqlx::query_as(
        "WITH withdrawn AS (
          UPDATE discord_chat_cards SET delivery_state='idle',pending_payload='{}',
            displayed_revision=LEAST(displayed_revision,revision-1),
            status=CASE WHEN pending_payload ? 'auto_continue' THEN status ELSE 'closed' END
            WHERE channel_id=$1 AND delivery_state='pending'
            AND (pending_payload ? 'auto_continue' OR card_token LIKE 'a1157e12a1157e12%')
            AND status='active' AND expires_at>clock_timestamp() RETURNING 1)
         SELECT EXISTS (SELECT FROM withdrawn), ARRAY(
            SELECT pending_origin FROM discord_chat_cards
            WHERE channel_id=$1 AND delivery_state IN ('unknown','confirmed')
              AND pending_origin IS NOT NULL AND pending_payload ? 'auto_continue'
              AND expires_at>clock_timestamp())",
    )
    .bind(channel as i64)
    .fetch_one(pool)
    .await
}

pub enum View {
    Shown,
    Hidden,
    Deleted,
}

pub async fn displayed(pool: &PgPool, token: &str, shown: i64, view: View) -> Result<(), Error> {
    let sql = match view {
        View::Shown => "UPDATE discord_chat_cards SET displayed_revision=$2 WHERE card_token=$1",
        View::Hidden => {
            "UPDATE discord_chat_cards SET displayed_revision=CASE WHEN delivery_state='pending' THEN LEAST($2,revision-1) ELSE $2 END,discord_view='none' WHERE card_token=$1"
        }
        View::Deleted => {
            "UPDATE discord_chat_cards SET displayed_revision=CASE WHEN delivery_state='pending' THEN LEAST($2,revision-1) ELSE $2 END,discord_view='none',answerable_until=LEAST(answerable_until,now()),
            status=CASE WHEN delivery_state IN ('pending','unknown') THEN status ELSE 'closed' END,
            expires_at=CASE WHEN kind IS NULL AND delivery_state NOT IN ('pending','unknown') THEN now() ELSE expires_at END
            WHERE card_token=$1 AND revision=$2"
        }
    };
    let update = sqlx::query(sql).bind(token).bind(shown);
    update.execute(pool).await?;
    Ok(())
}

pub async fn reopen(
    tx: &mut Transaction<'_, Postgres>,
    receipt: &super::turns::TurnReceipt<'_>,
    origin: &str,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE discord_chat_cards SET revision=revision+1,
            status=CASE WHEN answerable_until<=now() THEN 'closed' ELSE 'active' END,
            expires_at=CASE WHEN answerable_until IS NULL THEN expires_at
                WHEN answerable_until>now() THEN answerable_until ELSE now()+interval '24 hours' END,
            delivery_state='idle',pending_origin=NULL,pending_user_id=NULL,
            pending_payload=CASE WHEN pending_payload ? 'auto_continue' THEN
                jsonb_build_object('restored_notice', COALESCE(pending_payload->>'notice','')) END
            WHERE card_token=split_part($1,':',2) AND pending_origin=$1 AND channel_id::text=$2
            AND provider=$3 AND expires_at>now() AND ($4 OR pending_payload ? 'auto_continue')
            AND (card_token NOT LIKE 'a1157e12a1157e12%' OR status='active' AND NOT EXISTS(
                SELECT FROM kv_meta WHERE setting_name='answer_cutoff' AND scope_key=channel_id::text
                AND value::timestamptz>(snapshot#>>'{createSurface,dataModel,start}')::timestamptz))",
    )
    .bind(origin)
    .bind(receipt.channel_id)
    .bind(receipt.provider)
    .bind(receipt.outcome != super::turns::TerminalOutcome::Cancelled)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn renew_notice(
    pool: &PgPool,
    token: &str,
    revision: i64,
    (channel, message): (i64, i64),
    provider: &str,
    surface: &str,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE discord_chat_cards SET expires_at=now()+interval '24 hours'
         WHERE card_token=$1 AND revision=$2 AND channel_id=$3 AND card_message_id=$4
           AND provider=$5 AND status='active' AND delivery_state='idle' AND displayed_revision=revision
           AND snapshot#>>'{createSurface,surfaceId}'=$6 AND expires_at<=now()",
    )
    .bind(token).bind(revision).bind(channel).bind(message).bind(provider).bind(surface)
    .execute(pool).await?;
    Ok(())
}

pub async fn clear_finished_handoffs(pool: &PgPool, keys: Option<&[String]>) -> Result<(), Error> {
    sqlx::query(
        "UPDATE discord_chat_cards c SET snapshot=snapshot-'handoff',pending_user_id=NULL,pending_origin=NULL
        WHERE c.snapshot ? 'handoff' AND ($1::text[] IS NULL OR c.card_token=ANY($1))
        AND NOT EXISTS (
            SELECT FROM audit_logs a WHERE a.entity_type='delegation_target' AND a.entity_id=c.card_token
            AND c.status='active' AND NOT a.detail ? 'user_released_at' AND (
                NOT a.detail ? 'done' OR (a.detail ? 'user_stopped_at' AND a.detail->>'phase' IS DISTINCT FROM 'success')
                OR (NOT a.detail ? 'user_stopped_at' AND c.expires_at>now()
                    AND (a.detail->>'done')::bigint > extract(epoch from now()-interval '1 minute')))
        )"
    ).bind(keys).execute(pool).await?;
    Ok(())
}

pub async fn prepare_delegation(
    pool: &PgPool,
    key: &str,
    ticket: &str,
    user: u64,
) -> Result<(), String> {
    let changed = sqlx::query(
        "UPDATE discord_chat_cards c SET pending_origin=$2,pending_user_id=$3,expires_at=clock_timestamp()+interval '1 minute',
        snapshot=jsonb_set(c.snapshot,'{handoff,origin_id}',COALESCE(c.snapshot#>'{handoff,origin_id}',to_jsonb(gen_random_uuid()::text)))
        FROM audit_logs a WHERE c.card_token=$1 AND c.status='active' AND c.snapshot ? 'handoff'
        AND (c.pending_origin IS NULL OR c.expires_at<clock_timestamp())
        AND a.entity_type='delegation_target' AND a.entity_id=c.card_token
        AND a.detail->'card'->>'id'=c.card_message_id::text AND NOT a.detail ? 'user_released_at'
        AND a.detail ? 'user_stopped_at' AND a.detail->>'phase' IS DISTINCT FROM 'success'",
    )
    .bind(key)
    .bind(ticket)
    .bind(user as i64)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    if changed.rows_affected() != 1 {
        let reason = sqlx::query_scalar::<_, String>(
            "SELECT CASE WHEN a.detail->>'phase'='success' THEN 'restart_ended'
              WHEN a.detail ? 'user_released_at' THEN 'restart_already_released'
              WHEN NOT a.detail ? 'user_stopped_at' THEN 'restart_not_stopped'
              WHEN c.status='active' AND c.snapshot ? 'handoff' AND c.pending_origin IS NOT NULL THEN 'restart_claimed'
              ELSE 'restart_missing' END FROM audit_logs a LEFT JOIN discord_chat_cards c ON c.card_token=a.entity_id
              WHERE a.entity_type='delegation_target' AND a.entity_id=$1 ORDER BY a.id LIMIT 1",
        )
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
        return Err(reason.unwrap_or_else(|| "restart_missing".into()));
    }
    Ok(())
}

pub async fn end_delegation_click(pool: &PgPool, ticket: &str) -> Result<(), String> {
    sqlx::query(
        "UPDATE discord_chat_cards SET pending_origin=NULL,pending_user_id=NULL
        WHERE pending_origin=$1 AND snapshot ? 'handoff'",
    )
    .bind(ticket)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub async fn take_delegation(
    pool: &PgPool,
    worker: &str,
    ticket: &str,
) -> sqlx::Result<Option<(String, Value)>> {
    sqlx::query_as("UPDATE discord_chat_cards SET pending_user_id=NULL
        WHERE pending_origin=$1 AND agent_id=$2 AND status='active' AND pending_user_id IS NOT NULL AND snapshot ? 'handoff' AND expires_at>clock_timestamp()
        RETURNING card_token,snapshot->'handoff'")
        .bind(ticket).bind(worker).fetch_optional(pool).await
}
