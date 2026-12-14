use super::*;
use crate::services::message_outbox::{OutboxMessage, enqueue_remote_agent_on_tx};
use sqlx::{Postgres, Transaction};

const TIMEOUT_TEXT: &str = "외부 에이전트의 답변 시간이 지났습니다.";
const RETENTION_SECONDS: i32 = 7 * 24 * 60 * 60;
const MAX_WAKE_ATTEMPTS: i32 = 8;

fn digest(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

fn decimal_id(value: &str) -> bool {
    value
        .parse::<u64>()
        .is_ok_and(|id| id > 0 && id.to_string() == value)
}

pub async fn accept(pool: &PgPool, request: NewRequest<'_>) -> Result<Acceptance, Error> {
    if request.discord_message_id == 0
        || request.origin_guild_id == 0
        || request.origin_channel_id == 0
        || request.timeout_secs <= 0
        || request.text.trim().is_empty()
        || request.peer_identity.trim().is_empty()
        || request.mailbox_id.trim().is_empty()
        || !decimal_id(request.reply_bot_identity)
    {
        return Err(Error::InvalidInput);
    }
    let (message_id, guild, channel, input_digest) = (
        request.discord_message_id.to_string(),
        request.origin_guild_id.to_string(),
        request.origin_channel_id.to_string(),
        digest(request.text),
    );
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query_scalar(
        "INSERT INTO remote_agent_requests
         (request_id, discord_message_id, origin_guild_id, origin_channel_id, reply_bot_identity,
          service, peer_identity, mailbox_id, request_text, input_digest, accepted_at, deadline_at, next_wake_at)
         VALUES ($1,$2,$3,$4,$5,'dot',$6,$7,$8,$9,statement_timestamp(),
                 statement_timestamp()+make_interval(secs=>$10::double precision),statement_timestamp())
         ON CONFLICT (discord_message_id) DO NOTHING RETURNING request_id",
    )
    .bind(Uuid::new_v4())
    .bind(&message_id)
    .bind(&guild)
    .bind(&channel)
    .bind(request.reply_bot_identity)
    .bind(request.peer_identity)
    .bind(request.mailbox_id)
    .bind(request.text)
    .bind(&input_digest)
    .bind(f64::from(request.timeout_secs))
    .fetch_optional(&mut *tx)
    .await?;
    let result = if let Some(request_id) = inserted {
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

pub async fn contains_message(pool: &PgPool, message_id: u64) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM remote_agent_requests WHERE discord_message_id=$1)",
    )
    .bind(message_id.to_string())
    .fetch_one(pool)
    .await?)
}

pub async fn historical_channels(pool: &PgPool) -> Result<Vec<String>, Error> {
    Ok(
        sqlx::query_scalar("SELECT DISTINCT origin_channel_id FROM remote_agent_requests")
            .fetch_all(pool)
            .await?,
    )
}

pub async fn read(pool: &PgPool, id: Uuid, access: Access<'_>) -> Result<Request, Error> {
    let (request_id, text): (Uuid, Option<String>) = sqlx::query_as(
        "SELECT request_id, CASE WHEN state='open' AND deadline_at>statement_timestamp() THEN request_text END
         FROM remote_agent_requests
         WHERE request_id=$1 AND peer_identity=$2 AND mailbox_id=$3 AND $4>statement_timestamp()",
    )
    .bind(id).bind(access.peer_identity).bind(access.mailbox_id).bind(access.expires_at)
    .fetch_optional(pool).await?.ok_or(Error::Denied)?;
    Ok(Request {
        request_id,
        text: text.ok_or(Error::Expired)?,
    })
}

#[derive(sqlx::FromRow)]
struct Locked {
    request_id: Uuid,
    origin_channel_id: String,
    reply_bot_identity: String,
    deadline_at: DateTime<Utc>,
    state: String,
    reply_digest: Option<String>,
    outbox_id: Option<i64>,
}

pub async fn reply(
    pool: &PgPool,
    id: Uuid,
    access: Access<'_>,
    text: &str,
) -> Result<Settlement, Error> {
    if text.trim().is_empty() || text.encode_utf16().count() > 1600 {
        return Err(Error::InvalidInput);
    }
    let mut tx = pool.begin().await?;
    let row: Locked = sqlx::query_as(
        "SELECT request_id,origin_channel_id,reply_bot_identity,deadline_at,state,reply_digest,outbox_id
         FROM remote_agent_requests WHERE request_id=$1 AND peer_identity=$2 AND mailbox_id=$3 FOR UPDATE",
    )
    .bind(id).bind(access.peer_identity).bind(access.mailbox_id)
    .fetch_optional(&mut *tx).await?.ok_or(Error::Denied)?;
    let now = sqlx::query_scalar::<_, DateTime<Utc>>("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    if access.expires_at <= now {
        return Err(Error::Denied);
    }
    let result = match row.state.as_str() {
        "answered" if row.reply_digest.as_deref() == Some(digest(text).as_str()) => Settlement {
            outbox_id: row.outbox_id.ok_or(Error::Storage)?,
            duplicate: true,
        },
        "answered" => return Err(Error::Conflict),
        "open" if row.deadline_at > now => settle(&mut tx, &row, Some(text), now).await?,
        "open" | "timed_out" => return Err(Error::Expired),
        _ => return Err(Error::Storage),
    };
    tx.commit().await?;
    Ok(result)
}

pub async fn expire_due(pool: &PgPool, limit: i64) -> Result<usize, Error> {
    let mut tx = pool.begin().await?;
    let rows: Vec<Locked> = sqlx::query_as(
        "SELECT request_id,origin_channel_id,reply_bot_identity,deadline_at,state,reply_digest,outbox_id
         FROM remote_agent_requests WHERE state='open' AND deadline_at<=statement_timestamp()
         ORDER BY deadline_at,request_id LIMIT $1 FOR UPDATE SKIP LOCKED",
    )
    .bind(limit.clamp(0, 64)).fetch_all(&mut *tx).await?;
    let now = sqlx::query_scalar::<_, DateTime<Utc>>("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    for row in &rows {
        settle(&mut tx, row, None, now).await?;
    }
    tx.commit().await?;
    Ok(rows.len())
}

async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    row: &Locked,
    reply: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Settlement, Error> {
    let (state, source, reason) = if reply.is_some() {
        ("answered", SOURCE_REPLY, REASON_REPLY)
    } else {
        ("timed_out", SOURCE_TIMEOUT, REASON_TIMEOUT)
    };
    let target = format!("channel:{}", row.origin_channel_id);
    let session = format!("remote-agent:{}", row.request_id);
    let outbox_id = enqueue_remote_agent_on_tx(
        tx,
        OutboxMessage {
            target: &target,
            content: reply.unwrap_or(TIMEOUT_TEXT),
            bot: &row.reply_bot_identity,
            source,
            reason_code: Some(reason),
            session_key: Some(&session),
        },
        i64::from(RETENTION_SECONDS),
    )
    .await?
    .ok_or(Error::Storage)?;
    sqlx::query(
        "UPDATE remote_agent_requests SET state=$2, reply_text=$3, reply_digest=$4,
         settled_at=$5, outbox_id=$6, next_wake_at=NULL, wake_lease=NULL, wake_lease_until=NULL
         WHERE request_id=$1",
    )
    .bind(row.request_id)
    .bind(state)
    .bind(reply)
    .bind(reply.map(digest))
    .bind(now)
    .bind(outbox_id)
    .execute(&mut **tx)
    .await?;
    Ok(Settlement {
        outbox_id,
        duplicate: false,
    })
}

pub async fn claim_wake(pool: &PgPool, limit: i64) -> Result<Vec<WakeLease>, Error> {
    Ok(sqlx::query_as(
        "WITH due AS (
           SELECT request_id FROM remote_agent_requests
           WHERE state='open' AND deadline_at>statement_timestamp() AND next_wake_at<=statement_timestamp()
             AND wake_acked_at IS NULL AND wake_attempts<$2
             AND (wake_lease_until IS NULL OR wake_lease_until<=statement_timestamp())
           ORDER BY next_wake_at,request_id LIMIT $1 FOR UPDATE SKIP LOCKED
         )
         UPDATE remote_agent_requests r SET wake_lease=gen_random_uuid(),
           wake_lease_until=LEAST(r.deadline_at,statement_timestamp()+INTERVAL '30 seconds'),
           wake_attempts=r.wake_attempts+1
         FROM due WHERE r.request_id=due.request_id
         RETURNING r.request_id,r.peer_identity,r.mailbox_id,r.accepted_at,r.deadline_at,
                   r.wake_lease AS lease,r.wake_attempts AS attempt",
    )
    .bind(limit.clamp(0, 64)).bind(MAX_WAKE_ATTEMPTS).fetch_all(pool).await?)
}

pub async fn finish_wake(
    pool: &PgPool,
    lease: &WakeLease,
    result: WakeResult,
) -> Result<bool, Error> {
    let retry = (result == WakeResult::Retry && lease.attempt < MAX_WAKE_ATTEMPTS)
        .then(|| (1i32 << lease.attempt.clamp(0, 6)).min(60));
    Ok(sqlx::query(
        "UPDATE remote_agent_requests SET wake_lease=NULL,wake_lease_until=NULL,
           wake_acked_at=CASE WHEN $4 THEN statement_timestamp() END,
           next_wake_at=CASE WHEN statement_timestamp()+make_interval(secs=>$5::double precision)<deadline_at
                             THEN statement_timestamp()+make_interval(secs=>$5::double precision) END
         WHERE request_id=$1 AND wake_lease=$2 AND wake_attempts=$3 AND state='open'
           AND wake_lease_until>statement_timestamp() AND deadline_at>statement_timestamp()",
    )
    .bind(lease.request_id).bind(lease.lease).bind(lease.attempt)
    .bind(result == WakeResult::Accepted).bind(retry.map(f64::from))
    .execute(pool).await?.rows_affected() == 1)
}

pub async fn prune_content(pool: &PgPool, limit: i64) -> Result<u64, Error> {
    Ok(sqlx::query(
        "WITH old AS (
           SELECT request_id FROM remote_agent_requests
           WHERE settled_at<=statement_timestamp()-make_interval(secs=>$2::double precision)
             AND (request_text IS NOT NULL OR reply_text IS NOT NULL)
           ORDER BY settled_at LIMIT $1 FOR UPDATE SKIP LOCKED
         )
         UPDATE remote_agent_requests r SET request_text=NULL,reply_text=NULL,
           delivery_state=CASE WHEN r.state='answered' AND r.delivery_state='pending' THEN 'unknown' ELSE r.delivery_state END
         FROM old WHERE r.request_id=old.request_id",
    )
    .bind(limit.clamp(0, 64)).bind(f64::from(RETENTION_SECONDS)).execute(pool).await?.rows_affected())
}

const DELIVERY: &str = "SELECT r.request_id,r.reply_bot_identity,r.origin_channel_id,r.origin_guild_id,
         CASE WHEN r.state='answered' AND r.reply_text IS NULL THEN '' ELSE o.content END AS content,
         o.source,r.discord_post_started_at AS started_at,r.discord_message_id_sent AS message_id_sent,r.delivery_state
    FROM remote_agent_requests r JOIN message_outbox o ON o.id=r.outbox_id
    WHERE r.outbox_id=$1 AND o.target='channel:'||r.origin_channel_id AND o.bot=r.reply_bot_identity
      AND o.session_key='remote-agent:'||r.request_id::text
      AND o.source=CASE WHEN r.state='answered' THEN $3 ELSE $4 END
      AND o.reason_code=CASE WHEN r.state='answered' THEN $5 ELSE $6 END
      AND ((r.state='answered' AND r.reply_text IS NULL)
           OR o.content=CASE WHEN r.state='answered' THEN r.reply_text ELSE $2 END)";

fn delivery_query(
    sql: impl sqlx::SqlSafeStr,
    outbox_id: i64,
) -> sqlx::query::QueryAs<'static, Postgres, Delivery, sqlx::postgres::PgArguments> {
    sqlx::query_as(sql)
        .bind(outbox_id)
        .bind(TIMEOUT_TEXT)
        .bind(SOURCE_REPLY)
        .bind(SOURCE_TIMEOUT)
        .bind(REASON_REPLY)
        .bind(REASON_TIMEOUT)
}

pub async fn delivery(pool: &PgPool, outbox_id: i64) -> Result<Option<Delivery>, Error> {
    Ok(delivery_query(DELIVERY, outbox_id)
        .fetch_optional(pool)
        .await?)
}

pub async fn begin_delivery(pool: &PgPool, outbox_id: i64) -> Result<Option<Delivery>, Error> {
    let mut tx = pool.begin().await?;
    let locking = format!("{DELIVERY} FOR UPDATE OF r");
    let Some(current) = delivery_query(sqlx::AssertSqlSafe(locking), outbox_id)
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(None);
    };
    if current.delivery_state != "pending" {
        tx.commit().await?;
        return Ok(Some(current));
    }
    sqlx::query(
        "UPDATE remote_agent_requests SET
           delivery_state=CASE WHEN discord_post_started_at+INTERVAL '60 seconds'<=statement_timestamp()
                               THEN 'unknown' ELSE 'pending' END,
           discord_post_started_at=COALESCE(discord_post_started_at,statement_timestamp())
         WHERE outbox_id=$1",
    )
    .bind(outbox_id).execute(&mut *tx).await?;
    let current = delivery_query(DELIVERY, outbox_id)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(current)
}

pub async fn record_delivery(
    pool: &PgPool,
    outbox_id: i64,
    discord_message_id: u64,
) -> Result<bool, Error> {
    if discord_message_id == 0 {
        return Err(Error::InvalidInput);
    }
    Ok(sqlx::query(
        "UPDATE remote_agent_requests SET delivery_state='sent',discord_message_id_sent=$2
         WHERE outbox_id=$1 AND discord_post_started_at IS NOT NULL
           AND (discord_message_id_sent IS NULL OR discord_message_id_sent=$2)",
    )
    .bind(outbox_id)
    .bind(discord_message_id.to_string())
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

pub async fn mark_delivery_unknown(pool: &PgPool, outbox_id: i64) -> Result<bool, Error> {
    Ok(sqlx::query(
        "UPDATE remote_agent_requests SET delivery_state='unknown'
         WHERE outbox_id=$1 AND discord_post_started_at IS NOT NULL AND delivery_state IN ('pending','unknown')",
    )
    .bind(outbox_id).execute(pool).await?.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_postgres_db::TestPostgresDb;
    use chrono::Duration;

    #[tokio::test]
    async fn remote_agent_mailbox_settlement_and_leases_pg() {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let new = |id| NewRequest {
            discord_message_id: id,
            origin_guild_id: 10,
            origin_channel_id: 20,
            reply_bot_identity: "30",
            peer_identity: "first-peer",
            mailbox_id: "mailbox",
            text: "the original",
            timeout_secs: 600,
        };
        let access = Access {
            peer_identity: "first-peer",
            mailbox_id: "mailbox",
            expires_at: Utc::now() + Duration::hours(1),
        };
        let first = accept(&pool, new(100)).await.unwrap();
        assert!(!first.duplicate);
        let mut rebound = new(100);
        rebound.peer_identity = "second-peer";
        assert_eq!(
            accept(&pool, rebound).await.unwrap(),
            Acceptance {
                request_id: first.request_id,
                duplicate: true
            }
        );
        let mut conflict = new(100);
        conflict.origin_channel_id = 21;
        assert_eq!(accept(&pool, conflict).await, Err(Error::Conflict));
        let mut conflict = new(100);
        conflict.text = "other text";
        assert_eq!(accept(&pool, conflict).await, Err(Error::Conflict));
        assert!(contains_message(&pool, 100).await.unwrap());
        assert_eq!(historical_channels(&pool).await.unwrap(), ["20"]);
        let wrong_peer = Access {
            peer_identity: "second-peer",
            ..access
        };
        let wrong_box = Access {
            mailbox_id: "other",
            ..access
        };
        let expired = Access {
            expires_at: DateTime::<Utc>::UNIX_EPOCH,
            ..access
        };
        for wrong in [wrong_peer, wrong_box, expired] {
            assert!(matches!(
                read(&pool, first.request_id, wrong).await,
                Err(Error::Denied)
            ));
            assert_eq!(
                reply(&pool, first.request_id, wrong, "answer").await,
                Err(Error::Denied)
            );
        }
        assert_eq!(
            read(&pool, first.request_id, access).await.unwrap().text,
            "the original"
        );
        assert_eq!(
            reply(&pool, first.request_id, access, &"😀".repeat(801)).await,
            Err(Error::InvalidInput)
        );

        let a = claim_wake(&pool, 4).await.unwrap().pop().unwrap();
        assert_eq!(a.request_id, first.request_id);
        assert!(claim_wake(&pool, 4).await.unwrap().is_empty());
        sqlx::query("UPDATE remote_agent_requests SET wake_lease_until=now()-INTERVAL '1 second' WHERE request_id=$1")
            .bind(first.request_id).execute(&pool).await.unwrap();
        let b = claim_wake(&pool, 4).await.unwrap().pop().unwrap();
        assert_eq!(a.accepted_at, b.accepted_at);
        assert_eq!(a.deadline_at, b.deadline_at);
        assert_ne!(a.lease, b.lease);
        assert_eq!(b.attempt, a.attempt + 1);
        assert!(!finish_wake(&pool, &a, WakeResult::Accepted).await.unwrap());
        assert!(finish_wake(&pool, &b, WakeResult::Accepted).await.unwrap());
        assert!(claim_wake(&pool, 4).await.unwrap().is_empty());

        sqlx::raw_sql(
            "CREATE FUNCTION reject_remote_outbox() RETURNS trigger LANGUAGE plpgsql
              AS $$ BEGIN RAISE EXCEPTION 'fixture forces rollback'; END; $$;
             CREATE TRIGGER reject_remote_outbox BEFORE INSERT ON message_outbox
              FOR EACH ROW EXECUTE FUNCTION reject_remote_outbox();",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            reply(&pool, first.request_id, access, "answer").await,
            Err(Error::Storage)
        );
        assert!(read(&pool, first.request_id, access).await.is_ok());
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
        sqlx::query("DROP TRIGGER reject_remote_outbox ON message_outbox")
            .execute(&pool)
            .await
            .unwrap();

        let (one, two) = tokio::join!(
            reply(&pool, first.request_id, access, "answer"),
            reply(&pool, first.request_id, access, "answer"),
        );
        let (one, two) = (one.unwrap(), two.unwrap());
        assert_eq!(one.outbox_id, two.outbox_id);
        assert_ne!(one.duplicate, two.duplicate);
        assert_eq!(
            reply(&pool, first.request_id, access, "another").await,
            Err(Error::Conflict)
        );

        let delivery = begin_delivery(&pool, one.outbox_id).await.unwrap().unwrap();
        assert_eq!(delivery.origin_channel_id, "20");
        assert_eq!(delivery.origin_guild_id, "10");
        assert_eq!(delivery.reply_bot_identity, "30");
        assert_eq!(
            (delivery.source.as_str(), delivery.content.as_str()),
            (SOURCE_REPLY, "answer")
        );
        assert!(delivery.started_at.is_some());
        assert!(record_delivery(&pool, one.outbox_id, 40).await.unwrap());
        assert!(record_delivery(&pool, one.outbox_id, 40).await.unwrap());
        assert!(!record_delivery(&pool, one.outbox_id, 41).await.unwrap());

        let due = accept(&pool, new(101)).await.unwrap();
        sqlx::query(
            "UPDATE remote_agent_requests SET accepted_at=now()-INTERVAL '2 seconds',
               deadline_at=now()-INTERVAL '1 second' WHERE request_id=$1",
        )
        .bind(due.request_id)
        .execute(&pool)
        .await
        .unwrap();
        let (late, expired, concurrent) = tokio::join!(
            reply(&pool, due.request_id, access, "late"),
            expire_due(&pool, 4),
            expire_due(&pool, 4),
        );
        assert_eq!(late, Err(Error::Expired));
        assert_eq!(expired.unwrap() + concurrent.unwrap(), 1);
        let timed_out: i64 = sqlx::query_scalar(
            "SELECT outbox_id FROM remote_agent_requests WHERE request_id=$1 AND state='timed_out'",
        )
        .bind(due.request_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let timeout = begin_delivery(&pool, timed_out).await.unwrap().unwrap();
        assert_eq!(timeout.source, SOURCE_TIMEOUT);
        sqlx::query("UPDATE remote_agent_requests SET discord_post_started_at=now()-INTERVAL '61 seconds' WHERE outbox_id=$1")
            .bind(timed_out).execute(&pool).await.unwrap();
        assert_eq!(
            begin_delivery(&pool, timed_out)
                .await
                .unwrap()
                .unwrap()
                .delivery_state,
            "unknown"
        );
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 2);

        sqlx::query("UPDATE remote_agent_requests SET settled_at=now()-INTERVAL '8 days' WHERE request_id=$1")
            .bind(first.request_id).execute(&pool).await.unwrap();
        assert_eq!(prune_content(&pool, 4).await.unwrap(), 1);
        let retained: (bool, bool, i64) = sqlx::query_as(
            "SELECT request_text IS NULL AND reply_text IS NULL, reply_digest IS NOT NULL, outbox_id
             FROM remote_agent_requests WHERE request_id=$1"
        ).bind(first.request_id).fetch_one(&pool).await.unwrap();
        assert_eq!(retained, (true, true, one.outbox_id));
        let retired = begin_delivery(&pool, one.outbox_id).await.unwrap().unwrap();
        assert_eq!(retired.delivery_state, "sent");
        assert_eq!(retired.message_id_sent.as_deref(), Some("40"));
        assert!(retired.content.is_empty());
        assert!(accept(&pool, new(100)).await.unwrap().duplicate);
        assert!(
            reply(&pool, first.request_id, access, "answer")
                .await
                .unwrap()
                .duplicate
        );
        pool.close().await;
        fixture.drop().await;
    }
}
