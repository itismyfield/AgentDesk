use super::*;
use crate::config::remote_agents::ExternalCallLogTarget;
use sqlx::{Acquire, Postgres, Transaction};
use std::time::Duration;

mod delivery;
pub(super) use delivery::queue;
pub use delivery::{ASK_LOG_FINAL, ASK_LOG_REQUEST, Destination, destination};
use delivery::{MAX_QUESTION_UTF16, digest, pickup_secret, record_final_log, record_request_log};

const MAX_REGISTRATION_BYTES: usize = 65_536;
pub const PULL_RECEIPT: &str = "remote_agent.pull_receipt";
pub const PULL_PROGRESS: &str = "remote_agent.pull_progress";
fn pull_receipt_prefix(service: &str) -> &'static str {
    if remote_agents::is_hourly_pickup(service) {
        "다음 정시 확인 때 가져가요. 받는 곳: "
    } else {
        "다음에 확인할 때 가져가요(10분마다). 받는 곳: "
    }
}
pub const PICKED_UP: &str = "가져갔어요. 답을 기다리고 있어요.";
pub(super) const MAX_REPLY_UTF16: usize = 8000;
const CALL_FIELDS: &str = "request_id,service,reply_text AS reply,deadline_at,
    CASE WHEN service=ANY($3::text[]) AND state='registered' THEN 'waiting_for_pickup'
         WHEN service='grokbot' AND state='registered' AND wake_accepted
              AND wake_started_at<=statement_timestamp()-INTERVAL '2 minutes' THEN 'not_started'
         WHEN service='grokbot' AND state='registration_failed'
              AND terminal_digest IN ('reply_too_long','reply_rejected') THEN terminal_digest
         ELSE state END AS state,
    CASE WHEN service='grokbot' AND state='timed_out' AND terminal_digest IN ('not_started','start_unconfirmed')
         THEN 'start_unconfirmed'
         WHEN service='grokbot' AND terminal_digest='grok_timeout'
         THEN '그록봇 앱이 답하지 않았다. 맥의 허용 창이 떠 있을 수 있다'
         WHEN service='grokbot' AND terminal_digest='node_offline'
         THEN home_node || ' 노드가 꺼져 있어 그록봇에 보내지 못했다' END AS reason";

pub(super) fn endpoint(mailbox: &Mailbox) -> String {
    format!("{}|{}", mailbox.register, mailbox.replies)
}

pub async fn accept(pool: &PgPool, request: NewRequest<'_>) -> Result<Acceptance, Error> {
    if !crate::services::tui_input::input_key::is_discord_key(request.discord_message_id)
        || request.origin_guild_id == 0
        || request.origin_channel_id == 0
        || request.reply_bot_identity == 0
        || request.timeout_secs <= 0
        || request.text.trim().is_empty()
        || request.service.trim().is_empty()
        || !request.mailbox.local_only()
    {
        return Err(Error::InvalidInput);
    }
    let id = Uuid::new_v4();
    check_question(id, request.service, request.text)?;
    if (request.service == "grokbot") != request.grok_agent.is_some() {
        return Err(Error::InvalidInput);
    }
    let node = request.mailbox.node(request.service);
    let offline = offline(pool, request.service, node).await?;
    let (message_id, guild, channel, input_digest) = (
        request.discord_message_id.to_string(),
        request.origin_guild_id.to_string(),
        request.origin_channel_id.to_string(),
        if request.human_author {
            format!("human:{}", digest(request.text))
        } else {
            digest(request.text)
        },
    );
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query_scalar(
        "WITH new AS (INSERT INTO remote_agent_requests
         (request_id,discord_message_id,origin_guild_id,origin_channel_id,reply_bot_identity,
          service,home_node,mailbox,request_text,input_digest,accepted_at,deadline_at,grok_agent)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,statement_timestamp(),
                 statement_timestamp()+make_interval(secs=>$11::double precision),$13)
         ON CONFLICT (discord_message_id) DO NOTHING RETURNING request_id)
         SELECT request_id,pg_notify('adk_cluster_intake',json_build_array($12::text,'')::text) FROM new",
    )
    .bind(id)
    .bind(&message_id)
    .bind(&guild)
    .bind(&channel)
    .bind(request.reply_bot_identity.to_string())
    .bind(request.service)
    .bind(node)
    .bind(endpoint(request.mailbox))
    .bind(request.text)
    .bind(&input_digest)
    .bind(f64::from(request.timeout_secs))
    .bind(WAKE_TARGET)
    .bind(request.grok_agent)
    .fetch_optional(&mut *tx)
    .await?;
    let result = if let Some(request_id) = inserted {
        if offline || remote_agents::is_pull(request.service) {
            let row: Locked = sqlx::query_as(
                "SELECT *, FALSE AS late_reply FROM remote_agent_requests WHERE request_id=$1",
            )
            .bind(request_id)
            .fetch_one(&mut *tx)
            .await?;
            if offline {
                settle(&mut tx, &row, Terminal::Failed("node_offline")).await?;
            } else {
                let name = request
                    .display_name
                    .map(str::trim)
                    .filter(|name| {
                        !name.is_empty()
                            && name.chars().count() <= 80
                            && !name.chars().any(char::is_control)
                            && crate::utils::redact::redact_known_secrets(name) == *name
                    })
                    .unwrap_or_else(|| display_name(&row));
                let notice = format!("{}{name}", pull_receipt_prefix(request.service));
                queue_pull_display(&mut tx, &row, PULL_RECEIPT, &notice).await;
            }
        }
        Acceptance {
            request_id,
            duplicate: false,
        }
    } else {
        let request_id = sqlx::query_scalar(
            "SELECT request_id FROM remote_agent_requests
             WHERE discord_message_id=$1 AND origin_guild_id=$2 AND origin_channel_id=$3 AND input_digest=$4",
        )
        .bind(message_id).bind(guild).bind(channel).bind(input_digest)
        .fetch_optional(&mut *tx).await?.ok_or(Error::Conflict)?;
        Acceptance {
            request_id,
            duplicate: true,
        }
    };
    tx.commit().await?;
    Ok(result)
}

fn check_question(id: Uuid, service: &str, text: &str) -> Result<(), Error> {
    let registration = serde_json::json!({
        "request_id": id, "service": service, "text": text
    });
    if text.trim().is_empty()
        || text.contains('\0')
        || text.encode_utf16().count() > MAX_QUESTION_UTF16
        || registration.to_string().len() > MAX_REGISTRATION_BYTES
    {
        return Err(Error::InvalidInput);
    }
    if pickup_secret(text) || crate::utils::redact::redact_known_secrets(text) != text {
        return Err(Error::Secret);
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Asked {
    #[sqlx(flatten)]
    call: Call,
    own_caller: bool,
    same_question: bool,
}

async fn offline(pool: &PgPool, service: &str, node: &str) -> Result<bool, Error> {
    Ok(if service == "grokbot" && node != "single-node" {
        let ttl = crate::config::snapshot()
            .map(|c| c.cluster.lease_ttl_secs)
            .unwrap_or_else(|| crate::config::ClusterConfig::default().lease_ttl_secs);
        !crate::services::cluster::node_registry::list_worker_nodes(pool, ttl)
            .await
            .map_err(|_| Error::Storage)?
            .iter()
            .any(|n| n["instance_id"] == node && n["status"] == "online")
    } else {
        false
    })
}

pub async fn ask(pool: &PgPool, question: Question<'_>) -> Result<Call, Error> {
    ask_logged(pool, question, None).await
}

pub async fn ask_logged(
    pool: &PgPool,
    question: Question<'_>,
    target: Option<ExternalCallLogTarget>,
) -> Result<Call, Error> {
    if !question.mailbox.local_only() {
        return Err(Error::InvalidInput);
    }
    check_question(question.request_id, question.service, question.text)?;
    let input_digest = digest(question.text);
    let node = question.mailbox.node(question.service);
    let offline = offline(pool, question.service, node).await?;
    let mut tx = pool.begin().await?;
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO remote_agent_requests
         (request_id,caller_agent_id,service,home_node,mailbox,request_text,input_digest,
          accepted_at,deadline_at,state,settled_at,terminal_digest)
         SELECT $1,$2,$3,$4,$5,$6,$7,statement_timestamp(),
                statement_timestamp()+make_interval(secs=>$9::double precision),
                CASE WHEN $8 THEN 'registration_failed' ELSE 'registered' END,
                CASE WHEN $8 THEN statement_timestamp() END, CASE WHEN $8 THEN 'node_offline' END
         WHERE NOT $8 OR NOT EXISTS (SELECT 1 FROM remote_agent_requests
                                    WHERE caller_agent_id=$2 AND service=$3 AND settled_at IS NULL)
         ON CONFLICT DO NOTHING RETURNING request_id",
    )
    .bind(question.request_id)
    .bind(question.caller_agent_id)
    .bind(question.service)
    .bind(node)
    .bind(endpoint(question.mailbox))
    .bind(question.text)
    .bind(&input_digest)
    .bind(offline)
    .bind(f64::from(remote_agents::request_timeout_secs(
        question.service,
        remote_agents::is_pull(question.service),
    )))
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = inserted.filter(|_| !offline) {
        if let Some(target) = target.filter(|target| {
            target.caller == question.caller_agent_id && target.service == question.service
        }) {
            record_request_log(&mut tx, id, &target, question.text).await?;
        }
        sqlx::query("SELECT pg_notify('adk_cluster_intake',json_build_array($1::text,'')::text)")
            .bind(WAKE_TARGET)
            .execute(&mut *tx)
            .await?;
    }
    let asked: Asked = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {CALL_FIELDS},
                caller_agent_id IS NOT DISTINCT FROM $2 AS own_caller,
                (service=$4 AND input_digest=$5) AS same_question
         FROM remote_agent_requests
         WHERE request_id=$1 OR (caller_agent_id=$2 AND service=$4 AND settled_at IS NULL)
         ORDER BY request_id=$1 DESC LIMIT 1",
    )))
    .bind(question.request_id)
    .bind(question.caller_agent_id)
    .bind(remote_agents::pull_services())
    .bind(question.service)
    .bind(&input_digest)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Storage)?;
    tx.commit().await?;
    let same_number = asked.call.request_id == question.request_id;
    match (asked.own_caller, asked.same_question) {
        (false, _) => Err(Error::Denied),
        (true, true) => Ok(asked.call),
        (true, false) if same_number => Err(Error::Conflict),
        (true, false) => Err(Error::Busy),
    }
}

pub async fn answer(pool: &PgPool, caller: &str, request_id: Uuid) -> Result<Call, Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {CALL_FIELDS}
         FROM remote_agent_requests WHERE request_id=$1 AND caller_agent_id=$2",
    )))
    .bind(request_id)
    .bind(caller)
    .bind(remote_agents::pull_services())
    .fetch_optional(pool)
    .await?
    .ok_or(Error::Denied)
}

pub(super) async fn begin_wake(
    pool: &PgPool,
    mailbox: &Mailbox,
    agent: Option<&str>,
) -> Result<Vec<Wake>, Error> {
    let mut tx = pool.begin().await?;
    if agent.is_some() {
        sqlx::query("SELECT pg_advisory_xact_lock(11379,2)")
            .execute(&mut *tx)
            .await?;
    }
    let pending = sqlx::query_as(
        "WITH due AS (
           SELECT request_id FROM remote_agent_requests
           WHERE work_owner IS NULL AND home_node=$1 AND mailbox=$2 AND settled_at IS NULL
             AND (wake_started_at IS NULL OR (service=ANY($5::text[]) AND NOT wake_accepted
               AND wake_started_at<=statement_timestamp()-INTERVAL '30 seconds'))
             AND deadline_at>statement_timestamp()
             AND CASE WHEN $4::text IS NULL THEN service<>'grokbot'
                 ELSE service='grokbot' AND (grok_agent IS NOT NULL OR caller_agent_id IS NOT NULL)
                 AND COALESCE(grok_agent,'뉴스견')=$4 AND NOT EXISTS (
                   SELECT 1 FROM remote_agent_requests WHERE service='grokbot'
                     AND (grok_agent IS NOT NULL OR caller_agent_id IS NOT NULL)
                     AND COALESCE(grok_agent,'뉴스견')=$4 AND home_node=$1 AND mailbox=$2
                     AND settled_at IS NULL AND wake_started_at IS NOT NULL) END
           ORDER BY accepted_at,request_id LIMIT CASE WHEN $4 IS NOT NULL THEN 1 ELSE 4 END FOR UPDATE SKIP LOCKED
         ), begun AS (
           UPDATE remote_agent_requests r SET wake_started_at=clock_timestamp()
           FROM due WHERE r.request_id=due.request_id
           RETURNING r.request_id,r.service,r.request_text AS text,r.deadline_at,r.origin_channel_id IS NOT NULL AND starts_with(r.input_digest,'human:') AS direct
         )
         SELECT *,pg_notify('adk_cluster_intake',json_build_array($3::text,'')::text) FROM begun",
    )
    .bind(&mailbox.home_node)
    .bind(endpoint(mailbox))
    .bind(WAKE_TARGET)
    .bind(agent)
    .bind(remote_agents::pull_services())
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(pending)
}

#[derive(sqlx::FromRow)]
struct Locked {
    request_id: Uuid,
    service: String,
    caller_agent_id: Option<String>,
    external_call_log: Option<serde_json::Value>,
    late_reply: bool,
    origin_channel_id: Option<String>,
    reply_bot_identity: Option<String>,
    wake_started_at: Option<DateTime<Utc>>,
    wake_accepted: bool,
    deadline_at: DateTime<Utc>,
    state: String,
    progress_digests: Vec<String>,
    terminal_digest: Option<String>,
}

async fn lock(
    tx: &mut Transaction<'_, Postgres>,
    mailbox: &Mailbox,
    id: Uuid,
) -> Result<Locked, Error> {
    sqlx::query_as(
        "SELECT request_id,origin_channel_id,reply_bot_identity,wake_started_at,wake_accepted,
                deadline_at,state,progress_digests,terminal_digest,
                service,caller_agent_id,external_call_log,
                (caller_agent_id IS NOT NULL AND state IN ('timed_out','delivery_unknown') AND request_text IS NOT NULL
                 AND settled_at>clock_timestamp()-INTERVAL '7 days') AS late_reply
         FROM remote_agent_requests
         WHERE work_owner IS NULL AND request_id=$1 AND home_node=$2 AND mailbox=$3 AND wake_started_at IS NOT NULL FOR UPDATE",
    ).bind(id).bind(&mailbox.home_node).bind(endpoint(mailbox))
        .fetch_optional(&mut **tx).await?.ok_or(Error::Denied)
}

async fn enqueue(
    tx: &mut Transaction<'_, Postgres>,
    row: &Locked,
    reason: &str,
    text: &str,
) -> Result<Option<i64>, Error> {
    let (Some(channel), Some(bot)) = (&row.origin_channel_id, &row.reply_bot_identity) else {
        return Ok(None);
    };
    let key = format!(
        "remote-request:{}:{reason}:{}",
        row.request_id,
        digest(text)
    );
    queue(tx, (channel, bot), &key, reason, text)
        .await
        .map(Some)
}

fn display_name(row: &Locked) -> &str {
    row.origin_channel_id
        .as_deref()
        .and_then(|channel| channel.parse().ok())
        .and_then(remote_agents::binding)
        .filter(|binding| binding.service == row.service)
        .and_then(|binding| binding.reply_bot.as_deref())
        .unwrap_or(&row.service)
}

async fn registered_display_name(
    tx: &mut Transaction<'_, Postgres>,
    row: &Locked,
) -> Result<String, Error> {
    let text: Option<String> = sqlx::query_scalar(
        "SELECT m.content FROM remote_agent_requests r JOIN message_outbox m ON m.id=ANY(r.progress_outbox_ids)
         WHERE r.request_id=$1 AND m.reason_code=$2 AND m.target='channel:'||r.origin_channel_id
           AND m.bot=r.reply_bot_identity ORDER BY m.id LIMIT 1")
        .bind(row.request_id).bind(PULL_RECEIPT).fetch_optional(&mut **tx).await?;
    Ok(text
        .as_deref()
        .and_then(|text| text.strip_prefix(pull_receipt_prefix(&row.service)))
        .unwrap_or_else(|| display_name(row))
        .to_owned())
}

async fn queue_pull_display(
    tx: &mut Transaction<'_, Postgres>,
    row: &Locked,
    reason: &str,
    text: &str,
) {
    if row.origin_channel_id.is_none() {
        return;
    }
    let attempt = async {
        let mut display = tx.begin().await?;
        let Some(id) = enqueue(&mut display, row, reason, text).await? else {
            return Ok::<_, Error>(());
        };
        sqlx::query(
            "UPDATE remote_agent_requests SET
            progress_digests=array_append(progress_digests,$2),
            progress_outbox_ids=array_append(progress_outbox_ids,$3) WHERE request_id=$1",
        )
        .bind(row.request_id)
        .bind(digest(text))
        .bind(id)
        .execute(&mut *display)
        .await?;
        display.commit().await?;
        Ok(())
    }
    .await;
    if attempt.is_err() {
        tracing::warn!("remote mailbox display could not be queued");
    }
}

enum Terminal<'a> {
    Final(&'a str),
    Failed(&'a str),
    TimedOut,
    Rejected,
    Unknown,
}

async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    row: &Locked,
    outcome: Terminal<'_>,
) -> Result<(), Error> {
    let missing = if matches!(outcome, Terminal::TimedOut)
        && remote_agents::is_pull(&row.service)
        && row.origin_channel_id.is_some()
        && row.state != "progress"
    {
        let name = registered_display_name(tx, row).await?;
        format!(
            "{name}에서 확인하러 오지 않아 전하지 못했어요. 앱이 켜져 있는지 보고 다시 보내 주세요."
        )
    } else {
        String::new()
    };
    let (state, reason, content) = match outcome {
        Terminal::Final(text) => ("final", "remote_agent.reply", text),
        Terminal::Failed(code) => (
            "registration_failed",
            "remote_agent.reply_rejected",
            match code {
                "node_offline" => "연결할 컴퓨터가 꺼져 있어 질문을 보내지 못했어요.",
                "grok_timeout" => {
                    "앱이 응답하지 않아 요청을 마쳤어요. 앱의 허용 창을 확인해 주세요."
                }
                "reply_too_long" => "답변이 너무 길어 가져오지 못했어요.",
                _ => "답변을 확인하지 못해 요청을 마쳤어요.",
            },
        ),
        Terminal::TimedOut => (
            "timed_out",
            "remote_agent.timeout",
            if remote_agents::is_pull(&row.service)
                && row.origin_channel_id.is_some()
                && row.state != "progress"
            {
                missing.as_str()
            } else {
                "답변을 기다릴 시간이 지났어요. 원래 대화에서 진행 상황을 확인해 주세요."
            },
        ),
        Terminal::Rejected => (
            "registration_failed",
            "remote_agent.registration_failed",
            "다른 대화에 요청을 전달하지 못했어요. 다시 보내 주세요.",
        ),
        Terminal::Unknown => (
            "delivery_unknown",
            "remote_agent.delivery_unknown",
            "접수 여부를 확인하지 못했어요. 자동으로 다시 보내지 않아요. 원래 대화에서 요청을 확인해 주세요.",
        ),
    };
    let outbox_id = enqueue(tx, row, reason, content).await?;
    sqlx::query(
        "UPDATE remote_agent_requests SET state=$2,terminal_digest=$3,
           settled_at=COALESCE(settled_at,clock_timestamp()),outbox_id=$4,
           reply_text=CASE WHEN caller_agent_id IS NOT NULL AND $2='final' THEN $5 END,
           wake_accepted=($2<>'delivery_unknown' AND (wake_accepted OR $2='final'))
         WHERE request_id=$1",
    )
    .bind(row.request_id)
    .bind(state)
    .bind(match outcome {
        Terminal::Failed(code) if outbox_id.is_none() => code.to_owned(),
        Terminal::TimedOut
            if outbox_id.is_none()
                && row.service == "grokbot"
                && row.wake_accepted
                && row.state == "registered" =>
        {
            "start_unconfirmed".to_owned()
        }
        _ => digest(content),
    })
    .bind(outbox_id)
    .bind(content)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn finish_wake(
    pool: &PgPool,
    mailbox: &Mailbox,
    id: Uuid,
    result: WakeResult,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    let row = lock(&mut tx, mailbox, id).await?;
    let open = row.terminal_digest.is_none();
    let grok_failure = row.service == "grokbot" && matches!(result, WakeResult::Failed(_));
    if (open && (row.service != "grokbot" || row.deadline_at > Utc::now()))
        || (grok_failure && (open || row.late_reply))
    {
        match result {
            WakeResult::Accepted | WakeResult::Rejected | WakeResult::Unknown
                if row.wake_accepted => {}
            WakeResult::Busy => {
                sqlx::query(
                    "UPDATE remote_agent_requests SET wake_started_at=NULL
                     WHERE request_id=$1 AND service='grokbot'
                       AND state='registered' AND NOT wake_accepted",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            WakeResult::Progress if row.state == "progress" => {}
            WakeResult::Accepted | WakeResult::Progress => {
                sqlx::query(
                    "UPDATE remote_agent_requests SET wake_accepted=TRUE,
                     state=CASE WHEN $2 THEN 'progress' ELSE state END WHERE request_id=$1",
                )
                .bind(id)
                .bind(matches!(result, WakeResult::Progress))
                .execute(&mut *tx)
                .await?;
            }
            WakeResult::Rejected => settle(&mut tx, &row, Terminal::Rejected).await?,
            WakeResult::Failed(code) => settle(&mut tx, &row, Terminal::Failed(code)).await?,
            WakeResult::Unknown
                if row.service == "grokbot" || remote_agents::is_pull(&row.service) => {}
            WakeResult::Unknown => settle(&mut tx, &row, Terminal::Unknown).await?,
        }
    }
    tx.commit().await?;
    Ok(())
}

fn body_digest(text: &str) -> Result<String, Error> {
    if text.trim().is_empty()
        || text.contains('\0')
        || text.encode_utf16().count() > MAX_REPLY_UTF16
        || pickup_secret(text)
        || crate::utils::redact::contains_registered_secret(text)
    {
        return Err(Error::InvalidInput);
    }
    Ok(digest(text))
}

pub(super) async fn publish(
    pool: &PgPool,
    scope: &str,
    target: &remote_agents::Publication,
    id: Uuid,
    text: &str,
) -> Result<(), Error> {
    let hash = body_digest(text)?;
    let count = crate::domain::message_split::mailbox_parts(text).len() as i64;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(11379,1)")
        .execute(&mut *tx)
        .await?;
    let (existing, reserved): (Option<String>, i64) = sqlx::query_as(
        "SELECT (SELECT digest FROM remote_agent_delivery_batches WHERE publication_id=$1 AND publication_scope=$2),
          COALESCE(sum(b.part_count),0)::bigint FROM remote_agent_delivery_batches b
          LEFT JOIN message_outbox o ON o.id=b.outbox_id
          WHERE b.publication_id IS NOT NULL AND b.publication_scope=$2 AND
            CASE WHEN cardinality(b.confirmed)=b.part_count THEN greatest(b.confirmed_at,b.accepted_at)
                 WHEN o.status='held' THEN greatest(o.delivery_fence_checked_at,b.accepted_at)
                 ELSE 'infinity'::timestamptz END > statement_timestamp()-interval '1 hour'",
    ).bind(id).bind(scope).fetch_one(&mut *tx).await?;
    if let Some(existing) = existing {
        return (existing == hash).then_some(()).ok_or(Error::Conflict);
    }
    if reserved + count > 60 {
        return Err(Error::Busy);
    }
    let channel = target.channel_id.to_string();
    let bot = target.reply_bot_user_id.to_string();
    let key = format!("publication:{scope}:{id}");
    let outbox = queue(
        &mut tx,
        (&channel, &bot),
        &key,
        "remote_agent.publish",
        text,
    )
    .await?;
    sqlx::query("INSERT INTO remote_agent_delivery_batches
        (outbox_id,publication_id,channel,guild,bot,digest,part_count,publication_scope) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(outbox).bind(id).bind(channel).bind(target.guild_id.to_string()).bind(bot).bind(hash).bind(count).bind(scope)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn publication_starts(
    pool: &PgPool,
    scopes: &[String],
) -> Result<Vec<DateTime<Utc>>, Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(11379,1)")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "DELETE FROM remote_agent_delivery_batches WHERE outbox_id<0 AND publication_id=$1
           AND starts_with(publication_scope,'grokbot:') AND publication_scope<>ALL($2)",
    )
    .bind(Uuid::nil())
    .bind(scopes)
    .execute(&mut *tx)
    .await?;
    let mut starts = Vec::with_capacity(scopes.len());
    for scope in scopes {
        sqlx::query(
            "INSERT INTO remote_agent_delivery_batches
               (outbox_id,publication_id,channel,guild,bot,digest,part_count,confirmed,publication_scope)
             SELECT LEAST(min(outbox_id),0)-1,$1,'','','','',1,ARRAY[''],$2 FROM remote_agent_delivery_batches
             ON CONFLICT (publication_scope,publication_id) DO NOTHING",
        )
        .bind(Uuid::nil())
        .bind(scope)
        .execute(&mut *tx)
        .await?;
        starts.push(
            sqlx::query_scalar(
                "SELECT accepted_at FROM remote_agent_delivery_batches
                 WHERE publication_id=$1 AND publication_scope=$2",
            )
            .bind(Uuid::nil())
            .bind(scope)
            .fetch_one(&mut *tx)
            .await?,
        );
    }
    tx.commit().await?;
    Ok(starts)
}

pub(super) async fn receive(pool: &PgPool, mailbox: &Mailbox, reply: Reply) -> Result<(), Error> {
    receive_current(pool, mailbox, reply, remote_agents::external_call_log).await
}

async fn receive_current(
    pool: &PgPool,
    mailbox: &Mailbox,
    reply: Reply,
    lookup: impl FnOnce(&str, &str) -> Option<ExternalCallLogTarget>,
) -> Result<(), Error> {
    let text = &reply.text;
    let hash = body_digest(text)?;
    let mut tx = pool.begin().await?;
    let row = lock(&mut tx, mailbox, reply.request_id).await?;
    let pickup = remote_agents::is_pull(&row.service);
    if (row.service == "grokbot") != (reply.kind == Kind::GrokFinal)
        || pickup != matches!(reply.kind, Kind::PickleProgress | Kind::PickleFinal)
        || (pickup && reply.service.as_deref().unwrap_or("pickle") != row.service)
        || (!pickup && reply.service.is_some())
    {
        return Err(Error::Denied);
    }
    let progress = matches!(reply.kind, Kind::Progress | Kind::PickleProgress);
    if progress
        && ((!pickup && row.progress_digests.contains(&hash))
            || (pickup && row.state == "progress"))
    {
        return Ok(());
    }
    if row.state == "final" {
        return if progress || row.terminal_digest.as_ref() == Some(&hash) {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    let now = sqlx::query_scalar::<_, DateTime<Utc>>("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    if (row.terminal_digest.is_some() && !(row.service == "grokbot" && row.late_reply))
        || ((row.origin_channel_id.is_some() || row.service != "grokbot") && row.deadline_at <= now)
    {
        return Err(Error::Expired);
    }
    match reply.kind {
        Kind::Progress | Kind::PickleProgress => {
            progress_notice(&mut tx, &row, text, true).await?;
        }
        Kind::Final | Kind::GrokFinal | Kind::PickleFinal => {
            if let (Some(caller), Some(value)) = (
                row.caller_agent_id.as_deref(),
                row.external_call_log.as_ref(),
            ) && let Ok(target) = serde_json::from_value::<ExternalCallLogTarget>(value.clone())
                && lookup(caller, &row.service).as_ref() == Some(&target)
            {
                record_final_log(&mut tx, row.request_id, &target, text).await?;
            }
            settle(&mut tx, &row, Terminal::Final(text)).await?
        }
    }
    tx.commit().await?;
    Ok(())
}

async fn progress_notice(
    tx: &mut Transaction<'_, Postgres>,
    row: &Locked,
    text: &str,
    confirmed: bool,
) -> Result<(), Error> {
    let picked_up = confirmed && remote_agents::is_pull(&row.service);
    let notice = if picked_up {
        if row.state != "progress" {
            queue_pull_display(tx, row, PULL_PROGRESS, PICKED_UP).await;
        }
        None
    } else {
        enqueue(tx, row, "remote_agent.progress", text).await?
    };
    let (hashes, ids): (Vec<String>, Vec<i64>) =
        notice.map(|id| (digest(text), id)).into_iter().unzip();
    sqlx::query(
        "UPDATE remote_agent_requests SET state=CASE WHEN $4 THEN 'progress' ELSE state END,
          collected_at=CASE WHEN $5 THEN coalesce(collected_at,clock_timestamp()) ELSE collected_at END,
          wake_accepted=wake_accepted OR $4, progress_digests=progress_digests||$2::text[],
          progress_outbox_ids=progress_outbox_ids||$3::bigint[] WHERE request_id=$1",
    )
    .bind(row.request_id)
    .bind(hashes)
    .bind(ids)
    .bind(confirmed)
    .bind(picked_up)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

const WAIT_NOTICE: &str =
    "질문을 받은 지 10분이 지났어요. 답을 기다리고 있어요. 접수 후 40분이 되면 요청을 마쳐요.";
const NEXT_DUE: &str = "LEAST(deadline_at,
    CASE WHEN NOT wake_accepted AND service<>'grokbot' AND service<>ALL($2::text[])
        THEN wake_started_at+INTERVAL '30 seconds' END,
    CASE WHEN origin_channel_id IS NOT NULL AND service='grokbot'
         AND $1 <> ALL(progress_digests) THEN accepted_at+INTERVAL '10 minutes' END)";

pub(super) async fn next_expiry(pool: &PgPool) -> Result<Option<Duration>, Error> {
    let seconds: Option<f64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXTRACT(EPOCH FROM MIN({NEXT_DUE})-statement_timestamp())::double precision
         FROM remote_agent_requests WHERE work_owner IS NULL AND settled_at IS NULL",
    )))
    .bind(digest(WAIT_NOTICE))
    .bind(remote_agents::pull_services())
    .fetch_one(pool)
    .await?;
    Ok(seconds.map(|seconds| Duration::try_from_secs_f64(seconds).unwrap_or_default()))
}

pub(super) async fn expire_due(pool: &PgPool) -> Result<(), Error> {
    let now = sqlx::query_scalar("SELECT statement_timestamp()")
        .fetch_one(pool)
        .await?;
    expire_at(pool, now).await
}

async fn expire_at(pool: &PgPool, now: DateTime<Utc>) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    let rows: Vec<Locked> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT request_id,origin_channel_id,reply_bot_identity,wake_started_at,wake_accepted,
                deadline_at,state,progress_digests,terminal_digest,service,caller_agent_id,external_call_log,FALSE AS late_reply
         FROM remote_agent_requests WHERE work_owner IS NULL AND settled_at IS NULL AND {NEXT_DUE}<=$3
         ORDER BY deadline_at,request_id LIMIT 16 FOR UPDATE SKIP LOCKED",
    )))
    .bind(digest(WAIT_NOTICE)).bind(remote_agents::pull_services()).bind(now)
    .fetch_all(&mut *tx)
    .await?;
    for row in &rows {
        if row.deadline_at > now && row.service == "grokbot" {
            progress_notice(&mut tx, row, WAIT_NOTICE, false).await?;
            continue;
        }
        let direct_pull = row.origin_channel_id.is_some() && remote_agents::is_pull(&row.service);
        let outcome = if !direct_pull && row.wake_started_at.is_some() && !row.wake_accepted {
            Terminal::Unknown
        } else {
            Terminal::TimedOut
        };
        settle(&mut tx, row, outcome).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(super) async fn prune_content(pool: &PgPool) -> Result<(), Error> {
    sqlx::query(
        "WITH old AS (
           SELECT request_id FROM remote_agent_requests
           WHERE settled_at<=statement_timestamp()-INTERVAL '7 days' AND request_text IS NOT NULL
           ORDER BY settled_at LIMIT 64 FOR UPDATE SKIP LOCKED
         )
         UPDATE remote_agent_requests r SET request_text=NULL,reply_text=NULL
         FROM old WHERE r.request_id=old.request_id",
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub struct PullDisplay {
    pub request_id: Uuid,
    pub origin: u64,
    pub channel: u64,
    pub guild: u64,
    pub bot: u64,
    pub service: String,
    pub state: String,
    pub receipt: Option<(i64, String)>,
}

pub async fn lock_pull_display(
    pool: &PgPool,
    outbox: i64,
) -> Result<Option<(Transaction<'static, Postgres>, PullDisplay)>, Error> {
    use sqlx::Row;
    let mut tx = pool.begin().await?;
    let found = sqlx::query(
        "SELECT r.request_id,r.discord_message_id,r.origin_channel_id,r.origin_guild_id,r.reply_bot_identity,
                r.service,r.state,receipt.id AS receipt_id,receipt.content AS receipt_content
         FROM remote_agent_requests r LEFT JOIN LATERAL (
             SELECT m.id,m.content FROM message_outbox m
             WHERE m.id=ANY(r.progress_outbox_ids) AND m.reason_code=$3
                 AND m.target='channel:'||r.origin_channel_id AND m.bot=r.reply_bot_identity
             ORDER BY m.id LIMIT 1) receipt ON true
         WHERE (r.outbox_id=$1 OR r.progress_outbox_ids @> ARRAY[$1::bigint])
           AND r.service=ANY($2::text[]) AND r.discord_message_id IS NOT NULL
           AND r.caller_agent_id IS NULL AND r.work_owner IS NULL FOR UPDATE OF r",
    ).bind(outbox).bind(remote_agents::pull_services()).bind(PULL_RECEIPT)
        .fetch_optional(&mut *tx).await?;
    let Some(row) = found else {
        return Ok(None);
    };
    let id = |column: &str| {
        row.try_get::<&str, _>(column)?
            .parse::<u64>()
            .map_err(|_| Error::Storage)
    };
    let receipt_id: Option<i64> = row.try_get("receipt_id")?;
    let receipt = receipt_id
        .map(|id| Ok::<_, Error>((id, row.try_get("receipt_content")?)))
        .transpose()?;
    let display = PullDisplay {
        request_id: row.try_get("request_id")?,
        origin: id("discord_message_id")?,
        channel: id("origin_channel_id")?,
        guild: id("origin_guild_id")?,
        bot: id("reply_bot_identity")?,
        service: row.try_get("service")?,
        state: row.try_get("state")?,
        receipt,
    };
    Ok(Some((tx, display)))
}

pub async fn finish_pull_display(mut tx: Transaction<'static, Postgres>) -> Result<(), Error> {
    sqlx::query("SELECT pg_notify('adk_cluster_intake',json_build_array($1::text,'')::text)")
        .bind(WAKE_TARGET)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn remember_pull_receipt(
    pool: &PgPool,
    request: Uuid,
    outbox: i64,
    message: &str,
) -> Result<(), Error> {
    let changed = sqlx::query("UPDATE remote_agent_delivery_batches
        SET confirmed=ARRAY[$3::text], confirmed_at=clock_timestamp(), started_at=NULL
        WHERE request_id=$1 AND outbox_id=$2 AND started_at IS NOT NULL AND cardinality(confirmed)=0 AND part_count=1")
        .bind(request).bind(outbox).bind(message).execute(pool).await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

#[cfg(test)]
mod channel_tests;

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::cluster::node_registry;
    use crate::test_support::wait::{WAIT_CAP, poll_within};
    use axum::{Json, Router, http::StatusCode, routing::post};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    const GROK_ID: Uuid = Uuid::from_u128(12868);

    async fn ask_grokbot(pool: &PgPool, mailbox: &Mailbox) -> Call {
        ask(
            pool,
            Question {
                request_id: GROK_ID,
                caller_agent_id: "reader",
                service: "grokbot",
                mailbox,
                text: "search",
            },
        )
        .await
        .unwrap()
    }

    #[cfg(unix)]
    async fn grokbot_call(nodes: &[&str]) -> (Call, String) {
        use std::{env, fs, os::unix::fs::PermissionsExt};

        let mut config = crate::config::Config::default();
        config.cluster.enabled = true;
        if let Ok(node) = env::var("ADK_GROK_WORKER") {
            config.cluster.instance_id = Some(node);
            let mailbox = env::var("ADK_GROK_MAILBOX").unwrap();
            config.remote_agents.mailbox = Some(serde_json::from_str(&mailbox).unwrap());
            install(&config, false, true);
            assert!(is_home());
            let pool = PgPool::connect(&env::var("ADK_GROK_TEST_DB").unwrap())
                .await
                .unwrap();
            let worker = run(
                Arc::new(pool.clone()),
                futures::stream::pending(),
                Duration::from_millis(100),
            );
            let settled = poll_within(
                async || {
                    let call = answer(&pool, "reader", GROK_ID).await.unwrap();
                    match call.state.as_str() {
                        "final" | "registration_failed" => Ok(call),
                        _ => Err(call.state),
                    }
                },
                WAIT_CAP,
                "grokbot settlement",
            );
            let call = tokio::select! {
                () = worker => panic!("worker stopped"),
                result = settled => result.unwrap(),
            };
            return (call, fs::read_to_string("grok.calls").unwrap());
        }
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let socket = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let mut mailbox = json!({"home_node":"home","register":"127.0.0.1:1","replies":socket});
        if nodes != ["home"] {
            mailbox["grokbot_node"] = json!("login");
        }
        for node in nodes {
            config.cluster.instance_id = Some(node.to_string());
            node_registry::register_boot_for_tests(&pool, &config, config.cluster.role)
                .await
                .unwrap();
        }
        let mailbox = serde_json::from_value(mailbox).unwrap();
        assert_eq!(ask_grokbot(&pool, &mailbox).await.state, "registered");
        let dir = tempfile::tempdir().unwrap();
        let grok = dir.path().join("grok");
        fs::write(
            &grok,
            r#"#!/bin/sh
echo "$ADK_GROK_WORKER $1" >> "$0.calls"
if [ "$1" = send ]; then
    /bin/cat >/dev/null
    echo '{"state":"accepted"}'
elif [ "$ADK_GROK_WORKER" = home ] && [ ! -f "$0.pid" ]; then
    trap 'wait; exit 1' TERM
    /bin/sleep 17 &
    echo $! > "$0.pid"
    wait
else
    echo '{"state":"final","reply":"found"}'
fi
"#,
        )
        .unwrap();
        fs::set_permissions(&grok, fs::Permissions::from_mode(0o700)).unwrap();
        let test = std::thread::current().name().unwrap().to_owned();
        let workers = nodes
            .iter()
            .map(|node| {
                tokio::process::Command::new(env::current_exe().unwrap())
                    .args(["--exact", &test, "--nocapture"])
                    .current_dir(dir.path())
                    .env("ADK_GROK_WORKER", node)
                    .env("ADK_GROK_MAILBOX", serde_json::to_string(&mailbox).unwrap())
                    .env("ADK_GROK_TEST_DB", &db.database_url)
                    .env("PATH", dir.path())
                    .kill_on_drop(true)
                    .spawn()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        for mut worker in workers {
            assert!(worker.wait().await.unwrap().success());
        }
        let settled = answer(&pool, "reader", GROK_ID).await.unwrap();
        pool.close().await;
        db.drop().await;
        if nodes == ["home"] {
            let pid = fs::read_to_string(grok.with_extension("pid")).unwrap();
            assert!(!crate::services::process::process_is_alive(
                pid.trim().parse().unwrap()
            ));
        }
        (
            settled,
            fs::read_to_string(grok.with_extension("calls")).unwrap(),
        )
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn grokbot_stalled_read_closes_once_pg() {
        let (call, calls) = grokbot_call(&["home"]).await;
        assert_eq!(calls, "home send\nhome read\n");
        assert_eq!(call.state, "registration_failed");
        assert_eq!(
            call.reason.as_deref(),
            Some("그록봇 앱이 답하지 않았다. 맥의 허용 창이 떠 있을 수 있다")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn grokbot_only_selected_worker_sends_pg() {
        let (call, calls) = grokbot_call(&["home", "login"]).await;
        assert_eq!(calls, "login send\nlogin read\n");
        assert_eq!(call.reply.as_deref(), Some("found"));
    }

    #[tokio::test]
    async fn grokbot_offline_at_acceptance_pg() {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut config = crate::config::Config::default();
        config.cluster.enabled = true;
        config.cluster.instance_id = Some("login".into());
        config.cluster.heartbeat_interval_secs = 1;
        node_registry::register_boot_for_tests(&pool, &config, config.cluster.role)
            .await
            .unwrap();
        poll_within(
            async || {
                let nodes = node_registry::list_worker_nodes(&pool, 2).await?;
                nodes
                    .iter()
                    .any(|n| n["instance_id"] == "login" && n["status"] == "offline")
                    .then_some(())
                    .ok_or_else(|| "heartbeat still valid".into())
            },
            WAIT_CAP,
            "worker heartbeat expiry",
        )
        .await
        .unwrap();
        node_registry::run_leader_intake_retry_maintenance_once(&pool, "home", 1, 1, || None)
            .await
            .unwrap();
        let mailbox = serde_json::from_value(json!({
            "home_node":"home","grokbot_node":"login",
            "register":"127.0.0.1:1","replies":"127.0.0.1:2"
        }))
        .unwrap();
        let call = ask_grokbot(&pool, &mailbox).await;
        let stored = answer(&pool, "reader", GROK_ID).await.unwrap();
        pool.close().await;
        db.drop().await;
        assert_eq!(call.state, "registration_failed");
        assert_eq!(call.reason, stored.reason);
        assert!(call.reason.unwrap().contains("login"));
    }

    async fn outcome(pool: &PgPool, id: Uuid) -> (String, Option<i64>) {
        sqlx::query_as("SELECT state,outbox_id FROM remote_agent_requests WHERE request_id=$1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn synthetic_inputs_skip_remote_history_but_real_inputs_require_storage() {
        let pool = PgPool::connect_lazy("postgres://127.0.0.1:1/unused").unwrap();
        pool.close().await;
        let synthetic = crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
        assert_eq!(
            historical_messages(Some(&pool), vec![0, synthetic, u64::MAX]).await,
            Ok(HashSet::new())
        );
        assert_eq!(
            historical_messages(Some(&pool), vec![100, synthetic]).await,
            Err(Error::Storage)
        );
    }

    #[tokio::test]
    async fn external_call_log_keeps_exactly_one_question_and_final_with_original_binding_pg() {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let mailbox = Mailbox {
            home_node: "single-node".into(),
            grokbot_node: String::new(),
            register: "127.0.0.1:18100".parse().unwrap(),
            replies: "127.0.0.1:18101".parse().unwrap(),
        };
        let target = ExternalCallLogTarget {
            caller: "test-asker".into(),
            service: "dot".into(),
            channel_id: 42,
            guild_id: 43,
            reply_bot_user_id: 44,
            ingress_bot_user_id: 45,
            reply_bot: "fixture".into(),
            writer_user_id: None,
        };
        let long = "긴 질문 글".repeat(2000);
        let secret = "Authorization: Bearer fixture-never-post";
        let rows = || {
            sqlx::query_as::<_, (i64, String, String, i64)>(
                "SELECT o.id,o.reason_code,o.content,b.part_count FROM message_outbox o
             JOIN remote_agent_delivery_batches b ON b.outbox_id=o.id ORDER BY o.id",
            )
            .fetch_all(&pool)
        };
        let question = |request_id, text| Question {
            request_id,
            caller_agent_id: "test-asker",
            service: "dot",
            mailbox: &mailbox,
            text,
        };
        let send = |request_id, kind, text: &str| Reply {
            request_id,
            kind,
            service: None,
            text: text.to_owned(),
        };
        let current = |caller: &str, service: &str| {
            (caller == target.caller && service == target.service).then(|| target.clone())
        };
        let id = Uuid::new_v4();
        for request_id in [id, id, Uuid::new_v4()] {
            let call = ask_logged(&pool, question(request_id, &long), Some(target.clone()))
                .await
                .unwrap();
            assert_eq!(call.request_id, id);
        }
        let conflict = ask_logged(&pool, question(id, "different"), Some(target.clone())).await;
        assert_eq!(conflict.unwrap_err(), Error::Conflict);
        let posted = rows().await.unwrap();
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].1, ASK_LOG_REQUEST);
        assert!(posted[0].2.ends_with(&long));
        assert_eq!(posted[0].3, 1);
        let owner = destination(&pool, posted[0].0, &posted[0].2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(owner.external_call_log, Some(target.clone()));
        assert_eq!(owner.request_id, Some(id));
        assert_eq!((owner.channel, owner.guild, owner.bot), (42, 43, 44));
        assert!(matches!(
            destination(&pool, posted[0].0, "wrong text").await,
            Err(Error::Conflict)
        ));
        let wakes = begin_wake(&pool, &mailbox, None).await.unwrap();
        assert_eq!(wakes.len(), 1);
        assert!(!wakes[0].direct);
        receive_current(
            &pool,
            &mailbox,
            send(id, Kind::Progress, "working"),
            current,
        )
        .await
        .unwrap();
        assert_eq!(rows().await.unwrap(), posted);
        for _ in 0..2 {
            receive_current(&pool, &mailbox, send(id, Kind::Final, secret), current)
                .await
                .unwrap();
        }
        assert_eq!(
            answer(&pool, "test-asker", id)
                .await
                .unwrap()
                .reply
                .as_deref(),
            Some(secret)
        );
        let posted = rows().await.unwrap();
        assert_eq!(posted.len(), 2);
        assert_eq!(posted[1].1, ASK_LOG_FINAL);
        assert!(posted[1].2.contains("전체 글은 원래 기록에서 확인"));
        assert!(!posted[1].2.contains("fixture-never-post"));
        assert_eq!(posted[1].3, 1);
        let original: (Option<String>, Option<i64>) = sqlx::query_as(
            "SELECT origin_channel_id,outbox_id FROM remote_agent_requests WHERE request_id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(original, (None, None));
        let rebound = Uuid::new_v4();
        ask_logged(
            &pool,
            question(rebound, "another question"),
            Some(target.clone()),
        )
        .await
        .unwrap();
        assert_eq!(begin_wake(&pool, &mailbox, None).await.unwrap().len(), 1);
        let mut moved = target.clone();
        moved.reply_bot_user_id = 99;
        receive_current(
            &pool,
            &mailbox,
            send(rebound, Kind::Final, "answer kept"),
            |_, _| Some(moved),
        )
        .await
        .unwrap();
        receive_current(
            &pool,
            &mailbox,
            send(rebound, Kind::Final, "answer kept"),
            current,
        )
        .await
        .unwrap();
        assert_eq!(rows().await.unwrap().len(), 3);
        assert_eq!(
            answer(&pool, "test-asker", rebound)
                .await
                .unwrap()
                .reply
                .as_deref(),
            Some("answer kept")
        );
        let disabled = Uuid::new_v4();
        ask(&pool, question(disabled, "no log")).await.unwrap();
        assert_eq!(begin_wake(&pool, &mailbox, None).await.unwrap().len(), 1);
        receive_current(
            &pool,
            &mailbox,
            send(disabled, Kind::Final, "answer remains private"),
            current,
        )
        .await
        .unwrap();
        assert_eq!(rows().await.unwrap().len(), 3);
        sqlx::query("ALTER TABLE message_outbox ADD CONSTRAINT test_external_log_failure
             CHECK (reason_code <> 'remote_agent.ask_log_request' AND reason_code <> 'remote_agent.ask_log_final') NOT VALID")
            .execute(&pool).await.unwrap();
        let unavailable = Uuid::new_v4();
        ask_logged(
            &pool,
            question(unavailable, "question without log"),
            Some(target.clone()),
        )
        .await
        .unwrap();
        assert_eq!(begin_wake(&pool, &mailbox, None).await.unwrap().len(), 1);
        receive_current(
            &pool,
            &mailbox,
            send(unavailable, Kind::Final, "reply without log"),
            current,
        )
        .await
        .unwrap();
        assert_eq!(
            answer(&pool, "test-asker", unavailable)
                .await
                .unwrap()
                .reply
                .as_deref(),
            Some("reply without log")
        );
        assert_eq!(rows().await.unwrap().len(), 3);
        sqlx::query("ALTER TABLE message_outbox DROP CONSTRAINT test_external_log_failure")
            .execute(&pool)
            .await
            .unwrap();
        let final_failure = Uuid::new_v4();
        ask_logged(
            &pool,
            question(final_failure, "question before failure"),
            Some(target.clone()),
        )
        .await
        .unwrap();
        assert_eq!(begin_wake(&pool, &mailbox, None).await.unwrap().len(), 1);
        sqlx::query("ALTER TABLE message_outbox ADD CONSTRAINT test_final_log_failure CHECK (reason_code <> 'remote_agent.ask_log_final') NOT VALID")
            .execute(&pool).await.unwrap();
        receive_current(
            &pool,
            &mailbox,
            send(final_failure, Kind::Final, "final still stored"),
            current,
        )
        .await
        .unwrap();
        assert_eq!(
            answer(&pool, "test-asker", final_failure)
                .await
                .unwrap()
                .reply
                .as_deref(),
            Some("final still stored")
        );
        assert_eq!(rows().await.unwrap().len(), 4);
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn remote_agent_mailbox_settlement_and_leases_pg() {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let register = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let replies = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mailbox = Mailbox {
            home_node: "home".into(),
            grokbot_node: String::new(),
            register: register.local_addr().unwrap(),
            replies: replies.local_addr().unwrap(),
        };
        let observed = Arc::new(Mutex::new(Vec::<Value>::new()));
        let inbox = observed.clone();
        let requests = Router::new().route(
            "/requests",
            post(
                move |headers: axum::http::HeaderMap, Json(mut body): Json<Value>| {
                    let inbox = inbox.clone();
                    async move {
                        if let Some(direct) = headers.get("x-mailbox-direct") {
                            body["direct"] = json!(direct.to_str().unwrap());
                        }
                        if let Some(deadline) = headers.get("x-mailbox-deadline-ms") {
                            body["deadline"] = json!(deadline.to_str().unwrap());
                        }
                        let status = match body["text"].as_str() {
                            Some("reject") => StatusCode::UNPROCESSABLE_ENTITY,
                            Some("uncertain" | "interrupted") => StatusCode::BAD_GATEWAY,
                            _ => StatusCode::ACCEPTED,
                        };
                        inbox.lock().unwrap().push(body);
                        status
                    }
                },
            ),
        );
        let driver = tokio::spawn(async move { axum::serve(register, requests).await.unwrap() });
        let server = tokio::spawn(loopback::serve(pool.clone(), mailbox.clone(), replies));
        let new = |id| NewRequest {
            human_author: true,
            discord_message_id: id,
            origin_guild_id: 10,
            origin_channel_id: 20,
            reply_bot_identity: 30,
            display_name: None,
            service: "pilot",
            grok_agent: None,
            mailbox: &mailbox,
            text: "the original",
            timeout_secs: 600,
        };
        let initial = historical_messages(Some(&pool), vec![100, 101])
            .await
            .unwrap();
        assert!(initial.is_empty());
        let first = accept(&pool, new(100)).await.unwrap();
        let id = first.request_id;
        assert!(!first.duplicate);
        let rebound = NewRequest {
            service: "other",
            reply_bot_identity: 31,
            ..new(100)
        };
        assert_eq!(
            accept(&pool, rebound).await.unwrap(),
            Acceptance {
                request_id: id,
                duplicate: true
            }
        );
        assert_eq!(
            accept(
                &pool,
                NewRequest {
                    origin_channel_id: 21,
                    ..new(100)
                }
            )
            .await,
            Err(Error::Conflict)
        );
        assert_eq!(
            accept(
                &pool,
                NewRequest {
                    text: "changed",
                    ..new(100)
                }
            )
            .await,
            Err(Error::Conflict)
        );
        assert_eq!(
            historical_messages(Some(&pool), vec![100, 101])
                .await
                .unwrap(),
            HashSet::from([100])
        );
        let foreign = Mailbox {
            home_node: "not-home".into(),
            ..mailbox.clone()
        };
        let exposed = Mailbox {
            register: "192.0.2.1:9000".parse().unwrap(),
            ..mailbox.clone()
        };
        assert_eq!(
            loopback::pump(&pool, &exposed).await,
            Err(Error::InvalidInput)
        );
        loopback::pump(&pool, &foreign).await.unwrap();
        assert!(observed.lock().unwrap().is_empty());
        let (a, b) = tokio::join!(
            loopback::pump(&pool, &mailbox),
            loopback::pump(&pool, &mailbox)
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(
            observed.lock().unwrap().as_slice(),
            &[json!({
                "request_id":id,"service":"pilot","text":"the original","direct":"1"
            })]
        );
        assert_eq!(
            receive(
                &pool,
                &foreign,
                Reply {
                    request_id: id,
                    kind: Kind::Final,
                    service: None,
                    text: "forged".into()
                }
            )
            .await,
            Err(Error::Denied)
        );
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let callback = |request_id: Uuid, kind: &str, text: &str| {
            client
                .post(format!("http://{}/replies", mailbox.replies))
                .json(&json!({"request_id":request_id, "kind":kind,"text":text}))
        };
        assert_eq!(
            callback(id, "final", "answer")
                .header("Origin", "http://example.test")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            callback(id, "final", &"😀".repeat(4001))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        let long = "😀".repeat(4000);
        for text in ["step a", "step a", long.as_str()] {
            assert_eq!(
                callback(id, "progress", text)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NO_CONTENT
            );
        }
        assert_eq!(outcome(&pool, id).await, ("progress".into(), None));
        let (one, two) = tokio::join!(
            callback(id, "final", "answer").send(),
            callback(id, "final", "answer").send()
        );
        assert_eq!(one.unwrap().status(), StatusCode::NO_CONTENT);
        assert_eq!(two.unwrap().status(), StatusCode::NO_CONTENT);
        assert_eq!(
            callback(id, "final", "different")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        let replies: Vec<(i64, String)> =
            sqlx::query_as("SELECT id,content FROM message_outbox ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            replies.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(),
            ["step a", long.as_str(), "answer"]
        );
        let mut nonces = HashSet::new();
        for (outbox, text) in &replies {
            let target = destination(&pool, *outbox, text).await.unwrap().unwrap();
            assert_eq!((target.channel, target.guild, target.bot), (20, 10, 30));
            assert!(nonces.insert(target.nonce));
            assert!(matches!(
                destination(&pool, *outbox, "changed").await,
                Err(Error::Conflict)
            ));
        }
        assert_eq!(
            outcome(&pool, id).await,
            ("final".into(), Some(replies[2].0))
        );
        assert!(destination(&pool, -1, "answer").await.unwrap().is_none());
        let failed = accept(
            &pool,
            NewRequest {
                human_author: false,
                text: "reject",
                ..new(101)
            },
        )
        .await
        .unwrap()
        .request_id;
        let unknown = accept(
            &pool,
            NewRequest {
                text: "uncertain",
                ..new(102)
            },
        )
        .await
        .unwrap()
        .request_id;
        loopback::pump(&pool, &mailbox).await.unwrap();
        assert!(observed.lock().unwrap().contains(&json!({
            "request_id":failed, "service":"pilot", "text":"reject"
        })));
        assert_eq!(outcome(&pool, failed).await.0, "registration_failed");
        let failed_notice: String = sqlx::query_scalar(
            "SELECT content FROM message_outbox WHERE id=$1 AND reason_code='remote_agent.registration_failed'"
        ).bind(outcome(&pool, failed).await.1.unwrap()).fetch_one(&pool).await.unwrap();
        assert!(!failed_notice.is_empty());
        assert_eq!(outcome(&pool, unknown).await.0, "delivery_unknown");
        assert_eq!(
            callback(unknown, "final", "late")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::GONE
        );
        let crash = accept(
            &pool,
            NewRequest {
                text: "interrupted",
                ..new(103)
            },
        )
        .await
        .unwrap()
        .request_id;
        sqlx::query("ALTER TABLE message_outbox ADD CONSTRAINT reject_fixture CHECK (reason_code <> 'remote_agent.delivery_unknown') NOT VALID")
            .execute(&pool).await.unwrap();
        assert_eq!(loopback::pump(&pool, &mailbox).await, Err(Error::Storage));
        assert_eq!(outcome(&pool, crash).await, ("registered".into(), None));
        sqlx::query("ALTER TABLE message_outbox DROP CONSTRAINT reject_fixture")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE remote_agent_requests SET wake_started_at=now()-INTERVAL '31 seconds' WHERE request_id=$1")
            .bind(crash).execute(&pool).await.unwrap();
        loopback::pump(&pool, &mailbox).await.unwrap();
        let (a, b) = tokio::join!(expire_due(&pool), expire_due(&pool));
        a.unwrap();
        b.unwrap();
        loopback::pump(&pool, &mailbox).await.unwrap();
        for request in [unknown, crash] {
            assert_eq!(outcome(&pool, request).await.0, "delivery_unknown");
            assert_eq!(
                observed
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|body| body["request_id"] == json!(request))
                    .count(),
                1
            );
            let notices: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM message_outbox WHERE session_key LIKE $1 AND reason_code='remote_agent.delivery_unknown'
                    AND target='channel:20' AND bot='30' AND content<>''")
                .bind(format!("remote-request:{request}:%")).fetch_one(&pool).await.unwrap();
            assert_eq!(notices, 1);
        }
        let due = accept(&pool, new(104)).await.unwrap().request_id;
        loopback::pump(&pool, &mailbox).await.unwrap();
        sqlx::query(
            "UPDATE remote_agent_requests SET accepted_at=now()-INTERVAL '2 seconds',
               deadline_at=now()-INTERVAL '1 second' WHERE request_id=$1",
        )
        .bind(due)
        .execute(&pool)
        .await
        .unwrap();
        expire_due(&pool).await.unwrap();
        assert_eq!(outcome(&pool, due).await.0, "timed_out");
        sqlx::query("UPDATE remote_agent_requests SET settled_at=now()-INTERVAL '8 days' WHERE request_id=$1")
            .bind(id).execute(&pool).await.unwrap();
        prune_content(&pool).await.unwrap();
        let pruned:bool=sqlx::query_scalar("SELECT request_text IS NULL AND reply_text IS NULL FROM remote_agent_requests WHERE request_id=$1")
            .bind(id).fetch_one(&pool).await.unwrap();
        assert!(pruned && historical_message(Some(&pool), 100).await.unwrap());
        assert_eq!(
            callback(id, "final", "answer")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );

        let outbox_rows = || sqlx::query_scalar::<_, i64>("SELECT count(*) FROM message_outbox");
        let posted = outbox_rows().fetch_one(&pool).await.unwrap();
        let question = |request_id, caller_agent_id, text| Question {
            request_id,
            caller_agent_id,
            service: "dot",
            mailbox: &mailbox,
            text,
        };
        let asked = Uuid::new_v4();
        for number in [asked, asked, Uuid::new_v4()] {
            let call = ask(&pool, question(number, "asker", "which day?"))
                .await
                .unwrap();
            assert_eq!(
                (call.request_id, call.state.as_str()),
                (asked, "registered")
            );
        }
        let secret = format!("Authorization: Bearer {}", "fixture-credential");
        let oversized = "가".repeat(22_000);
        for (number, caller, text, refusal) in [
            (asked, "asker", "another day?", Error::Conflict),
            (Uuid::new_v4(), "asker", "another day?", Error::Busy),
            (asked, "stranger", "which day?", Error::Denied),
            (Uuid::new_v4(), "stranger", secret.as_str(), Error::Secret),
            (Uuid::new_v4(), "stranger", "a\0b", Error::InvalidInput),
            (
                Uuid::new_v4(),
                "stranger",
                oversized.as_str(),
                Error::InvalidInput,
            ),
        ] {
            let refused = ask(&pool, question(number, caller, text)).await;
            assert_eq!(refused.unwrap_err(), refusal);
        }
        loopback::pump(&pool, &mailbox).await.unwrap();
        loopback::pump(&pool, &mailbox).await.unwrap();
        let sent = observed.lock().unwrap().clone();
        assert_eq!(
            sent.iter()
                .filter(|body| body["service"] == "dot")
                .collect::<Vec<_>>(),
            [&json!({"request_id":asked,"service":"dot","text":"which day?"})]
        );
        let status = |request, kind: &'static str, text: &'static str| {
            let sending = callback(request, kind, text).send();
            async move { sending.await.unwrap().status() }
        };
        assert_eq!(
            status(asked, "progress", "wake unconfirmed").await,
            StatusCode::NO_CONTENT
        );
        let (one, two) = tokio::join!(
            status(asked, "final", "Friday"),
            status(asked, "final", "Friday")
        );
        assert_eq!(
            [one, two, status(asked, "final", "Monday").await],
            [
                StatusCode::NO_CONTENT,
                StatusCode::NO_CONTENT,
                StatusCode::CONFLICT
            ]
        );
        for _ in 0..2 {
            let call = answer(&pool, "asker", asked).await.unwrap();
            assert_eq!(
                (call.state.as_str(), call.reply.as_deref()),
                ("final", Some("Friday"))
            );
        }
        assert_eq!(
            answer(&pool, "stranger", asked).await.unwrap_err(),
            Error::Denied
        );
        let pickup = Uuid::new_v4();
        let before_ask = Utc::now();
        let waiting = ask(
            &pool,
            Question {
                service: "pickle",
                ..question(pickup, "asker", "read")
            },
        )
        .await
        .unwrap();
        assert_eq!(waiting.state, "waiting_for_pickup");
        let accepted_at = waiting.deadline_at - chrono::Duration::minutes(40);
        assert!((before_ask..=Utc::now()).contains(&accepted_at));
        loopback::pump(&pool, &mailbox).await.unwrap();
        assert!(observed.lock().unwrap().contains(&json!({
            "request_id": pickup, "service": "pickle", "text": "read",
            "deadline": waiting.deadline_at.timestamp_millis().to_string()
        })));
        assert_eq!(
            status(pickup, "final", "wrong service").await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(asked, "pickle_final", "Friday").await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status(pickup, "pickle_progress", "picked up").await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            answer(&pool, "asker", pickup).await.unwrap().state,
            "progress"
        );
        assert_eq!(
            status(pickup, "pickle_final", "read it").await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            answer(&pool, "asker", pickup)
                .await
                .unwrap()
                .reply
                .as_deref(),
            Some("read it")
        );
        for (text, state) in [
            ("reject", "registration_failed"),
            ("uncertain", "delivery_unknown"),
            ("silent", "timed_out"),
        ] {
            let number = Uuid::new_v4();
            ask(&pool, question(number, "asker", text)).await.unwrap();
            loopback::pump(&pool, &mailbox).await.unwrap();
            sqlx::query(
                "UPDATE remote_agent_requests SET accepted_at=now()-INTERVAL '2 seconds',
                   deadline_at=now()-INTERVAL '1 second' WHERE request_id=$1",
            )
            .bind(number)
            .execute(&pool)
            .await
            .unwrap();
            expire_due(&pool).await.unwrap();
            let call = answer(&pool, "asker", number).await.unwrap();
            assert_eq!((call.state.as_str(), call.reply), (state, None));
        }
        assert_eq!(outbox_rows().fetch_one(&pool).await.unwrap(), posted);
        for (request, change) in [
            (asked, "origin_channel_id='20'"),
            (id, "caller_agent_id='asker'"),
        ] {
            let mixed = format!("UPDATE remote_agent_requests SET {change} WHERE request_id=$1");
            assert!(
                sqlx::query(sqlx::AssertSqlSafe(mixed))
                    .bind(request)
                    .execute(&pool)
                    .await
                    .is_err()
            );
        }
        server.abort();
        driver.abort();
        pool.close().await;
        fixture.drop().await;
    }
}
