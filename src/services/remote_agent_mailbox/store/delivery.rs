use super::super::error::Error;
use crate::config::remote_agents::ExternalCallLogTarget;
use crate::services::message_outbox::{OutboxMessage, enqueue_outbox_pg_on_tx_with_ttl};
use chrono::{DateTime, Utc};
use sqlx::{Acquire, PgPool, Postgres, Transaction};
use uuid::Uuid;

const RETENTION_SECONDS: i64 = 7 * 24 * 60 * 60;
pub(super) const MAX_QUESTION_UTF16: usize = 32_768;

pub(super) fn digest(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

pub(super) fn pickup_secret(text: &str) -> bool {
    static PATTERN: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?:pickle|muse)_[0-9a-f]{64}").unwrap());
    PATTERN.is_match(text)
}

pub(in crate::services::remote_agent_mailbox) async fn queue(
    tx: &mut Transaction<'_, Postgres>,
    (channel, bot): (&str, &str),
    session: &str,
    reason: &str,
    text: &str,
) -> Result<i64, Error> {
    let target = format!("channel:{channel}");
    enqueue_outbox_pg_on_tx_with_ttl(
        tx,
        OutboxMessage {
            target: &target,
            content: text,
            bot,
            source: "system",
            reason_code: Some(reason),
            session_key: Some(session),
        },
        RETENTION_SECONDS,
    )
    .await?
    .ok_or(Error::Storage)
}

pub const ASK_LOG_REQUEST: &str = "remote_agent.ask_log_request";
pub const ASK_LOG_FINAL: &str = "remote_agent.ask_log_final";

fn external_log_content(target: &ExternalCallLogTarget, final_reply: bool, body: &str) -> String {
    let kind = if final_reply {
        "외부 답변"
    } else {
        "외부 질문"
    };
    let (from, to) = if final_reply {
        (&target.service, &target.caller)
    } else {
        (&target.caller, &target.service)
    };
    let text = format!("[{kind} · {from} → {to}]\n{body}");
    if pickup_secret(&text)
        || text.contains('\0')
        || text.encode_utf16().count() > MAX_QUESTION_UTF16 + 512
        || crate::utils::redact::redact_known_secrets(&text) != text
    {
        format!("[{kind}] 전체 글은 원래 기록에서 확인해 주세요.")
    } else {
        text
    }
}

async fn queue_external_log(
    tx: &mut Transaction<'_, Postgres>,
    request_id: Uuid,
    target: &ExternalCallLogTarget,
    final_reply: bool,
    body: &str,
) -> Result<(), Error> {
    let reason = if final_reply {
        ASK_LOG_FINAL
    } else {
        ASK_LOG_REQUEST
    };
    let text = external_log_content(target, final_reply, body);
    let hash = digest(&text);
    let channel = target.channel_id.to_string();
    let guild = target.guild_id.to_string();
    let bot = target.reply_bot_user_id.to_string();
    let key = format!("remote-request:{request_id}:{reason}");
    let outbox = queue(tx, (&channel, &bot), &key, reason, &text).await?;
    sqlx::query(
        "INSERT INTO remote_agent_delivery_batches
         (outbox_id,request_id,channel,guild,bot,digest,part_count,external_call_log)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(outbox)
    .bind(request_id)
    .bind(channel)
    .bind(guild)
    .bind(bot)
    .bind(hash)
    .bind(1i64)
    .bind(sqlx::types::Json(target))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn record_request_log(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    target: &ExternalCallLogTarget,
    body: &str,
) -> Result<(), Error> {
    let mut log = tx.begin().await?;
    let result = async {
        queue_external_log(&mut log, id, target, false, body).await?;
        sqlx::query("UPDATE remote_agent_requests SET external_call_log=$2 WHERE request_id=$1")
            .bind(id)
            .bind(sqlx::types::Json(target))
            .execute(&mut *log)
            .await?;
        Ok::<_, Error>(())
    }
    .await;
    if result.is_ok() {
        log.commit().await?;
    } else {
        log.rollback().await?;
        tracing::warn!("external call request log withheld");
    }
    Ok(())
}

pub(super) async fn record_final_log(
    tx: &mut Transaction<'_, Postgres>,
    request_id: Uuid,
    target: &ExternalCallLogTarget,
    body: &str,
) -> Result<(), Error> {
    let mut log = tx.begin().await?;
    if queue_external_log(&mut log, request_id, target, true, body)
        .await
        .is_ok()
    {
        log.commit().await?;
    } else {
        log.rollback().await?;
        tracing::warn!("external call final log withheld");
    }
    Ok(())
}

pub struct Destination {
    pub request_id: Option<Uuid>,
    pub channel: u64,
    pub guild: u64,
    pub bot: u64,
    pub nonce: String,
    pub confirmed: Vec<String>,
    pub started: Option<DateTime<Utc>>,
    pub publication: Option<String>,
    pub external_call_log: Option<ExternalCallLogTarget>,
}

pub async fn destination(
    pool: &PgPool,
    id: i64,
    content: &str,
) -> Result<Option<Destination>, Error> {
    use crate::domain::message_split::mailbox_parts;
    use sqlx::Row;
    let count = mailbox_parts(content).len() as i64;
    let Some(owner) = sqlx::query(
        "WITH fresh AS (
           INSERT INTO remote_agent_delivery_batches
             (outbox_id,channel,guild,bot,request_id,digest,part_count)
           SELECT $1,origin_channel_id,origin_guild_id,reply_bot_identity,request_id,
                  CASE WHEN outbox_id=$1 THEN terminal_digest
                  ELSE progress_digests[array_position(progress_outbox_ids,$1)] END,$2
           FROM remote_agent_requests WHERE outbox_id=$1 OR progress_outbox_ids @> ARRAY[$1::bigint]
           ON CONFLICT DO NOTHING RETURNING *
         ) SELECT * FROM fresh UNION ALL SELECT * FROM remote_agent_delivery_batches WHERE outbox_id=$1",
    ).bind(id).bind(count).fetch_optional(pool).await? else {
        return Ok(None);
    };
    let expected: String = owner.try_get("digest")?;
    let publication: Option<Uuid> = owner.try_get("publication_id")?;
    let request_id: Option<Uuid> = owner.try_get("request_id")?;
    let request = publication.or(request_id).ok_or(Error::Storage)?;
    let external_call_log = owner
        .try_get::<Option<sqlx::types::Json<ExternalCallLogTarget>>, _>("external_call_log")?
        .map(|value| value.0);
    let count = if external_call_log.is_some() {
        1
    } else {
        count
    };
    if expected != digest(content) || owner.try_get::<i64, _>("part_count")? != count {
        return Err(Error::Conflict);
    }
    let parse = |key: &str| {
        owner
            .try_get::<&str, _>(key)?
            .parse()
            .map_err(|_| Error::Storage)
    };
    Ok(Some(Destination {
        request_id,
        channel: parse("channel")?,
        guild: parse("guild")?,
        bot: parse("bot")?,
        nonce: format!("ra_{}", &digest(&format!("{request}:{id}"))[..21]),
        confirmed: owner.try_get("confirmed")?,
        started: owner.try_get("started_at")?,
        publication: publication
            .map(|_| owner.try_get("publication_scope"))
            .transpose()?,
        external_call_log,
    }))
}
