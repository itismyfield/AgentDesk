use super::*;
use crate::services::message_outbox::{OutboxMessage, enqueue_outbox_pg_on_tx_with_ttl};
use sqlx::{Postgres, Transaction};

const RETENTION_SECONDS: i64 = 7 * 24 * 60 * 60;

fn digest(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

fn endpoint(mailbox: &Mailbox) -> String {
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
    let (message_id, guild, channel, input_digest) = (
        request.discord_message_id.to_string(),
        request.origin_guild_id.to_string(),
        request.origin_channel_id.to_string(),
        digest(request.text),
    );
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query_scalar(
        "INSERT INTO remote_agent_requests
         (request_id,discord_message_id,origin_guild_id,origin_channel_id,reply_bot_identity,
          service,home_node,mailbox,request_text,input_digest,accepted_at,deadline_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,statement_timestamp(),
                 statement_timestamp()+make_interval(secs=>$11::double precision))
         ON CONFLICT (discord_message_id) DO NOTHING RETURNING request_id",
    )
    .bind(Uuid::new_v4())
    .bind(&message_id)
    .bind(&guild)
    .bind(&channel)
    .bind(request.reply_bot_identity.to_string())
    .bind(request.service)
    .bind(&request.mailbox.home_node)
    .bind(endpoint(request.mailbox))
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

pub(super) async fn begin_wake(pool: &PgPool, mailbox: &Mailbox) -> Result<Vec<Wake>, Error> {
    Ok(sqlx::query_as(
        "WITH due AS (
           SELECT request_id FROM remote_agent_requests
           WHERE home_node=$1 AND mailbox=$2 AND settled_at IS NULL AND wake_started_at IS NULL
             AND deadline_at>statement_timestamp()
           ORDER BY accepted_at,request_id LIMIT 4 FOR UPDATE SKIP LOCKED
         )
         UPDATE remote_agent_requests r SET wake_started_at=clock_timestamp()
         FROM due WHERE r.request_id=due.request_id
         RETURNING r.request_id,r.service,r.request_text AS text,r.deadline_at",
    )
    .bind(&mailbox.home_node)
    .bind(endpoint(mailbox))
    .fetch_all(pool)
    .await?)
}

#[derive(sqlx::FromRow)]
struct Locked {
    request_id: Uuid,
    origin_channel_id: String,
    reply_bot_identity: String,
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
                deadline_at,state,progress_digests,terminal_digest
         FROM remote_agent_requests
         WHERE request_id=$1 AND home_node=$2 AND mailbox=$3 AND wake_started_at IS NOT NULL FOR UPDATE",
    ).bind(id).bind(&mailbox.home_node).bind(endpoint(mailbox))
        .fetch_optional(&mut **tx).await?.ok_or(Error::Denied)
}

async fn enqueue(
    tx: &mut Transaction<'_, Postgres>,
    row: &Locked,
    reason: &str,
    text: &str,
) -> Result<i64, Error> {
    let target = format!("channel:{}", row.origin_channel_id);
    let session = format!("remote-request:{}:{}", row.request_id, digest(text));
    enqueue_outbox_pg_on_tx_with_ttl(
        tx,
        OutboxMessage {
            target: &target,
            content: text,
            bot: &row.reply_bot_identity,
            source: "system",
            reason_code: Some(reason),
            session_key: Some(&session),
        },
        RETENTION_SECONDS,
    )
    .await?
    .ok_or(Error::Storage)
}

enum Terminal<'a> {
    Final(&'a str),
    TimedOut,
    Rejected,
    Unknown,
}

async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    row: &Locked,
    outcome: Terminal<'_>,
) -> Result<(), Error> {
    let (state, reason, content) = match outcome {
        Terminal::Final(text) => ("final", "remote_agent.reply", text),
        Terminal::TimedOut => (
            "timed_out",
            "remote_agent.timeout",
            "외부 에이전트의 답변 시간이 지났습니다.",
        ),
        Terminal::Rejected => (
            "registration_failed",
            "remote_agent.registration_failed",
            "외부 에이전트 우편함에 요청을 등록하지 못했습니다.",
        ),
        Terminal::Unknown => (
            "delivery_unknown",
            "remote_agent.delivery_unknown",
            "외부 에이전트의 요청 접수를 확인하지 못했습니다. 중복을 막기 위해 다시 보내지 않습니다.",
        ),
    };
    let outbox_id = enqueue(tx, row, reason, content).await?;
    sqlx::query(
        "UPDATE remote_agent_requests SET state=$2,terminal_digest=$3,
           settled_at=clock_timestamp(),outbox_id=$4,reply_text=CASE WHEN $2='final' THEN $5 END,
           wake_accepted=wake_accepted OR $2='final'
         WHERE request_id=$1",
    )
    .bind(row.request_id)
    .bind(state)
    .bind(digest(content))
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
    if row.terminal_digest.is_none() && !row.wake_accepted {
        match result {
            WakeResult::Accepted => {
                sqlx::query(
                    "UPDATE remote_agent_requests SET wake_accepted=TRUE WHERE request_id=$1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            WakeResult::Rejected => settle(&mut tx, &row, Terminal::Rejected).await?,
            WakeResult::Unknown => settle(&mut tx, &row, Terminal::Unknown).await?,
        }
    }
    tx.commit().await?;
    Ok(())
}

pub(super) async fn receive(pool: &PgPool, mailbox: &Mailbox, reply: Reply) -> Result<(), Error> {
    let text = &reply.text;
    if text.trim().is_empty() || text.encode_utf16().count() > 1600 {
        return Err(Error::InvalidInput);
    }
    let mut tx = pool.begin().await?;
    let row = lock(&mut tx, mailbox, reply.request_id).await?;
    let hash = digest(text);
    if reply.kind == Kind::Progress && row.progress_digests.contains(&hash) {
        return Ok(());
    }
    if row.state == "final" {
        return if reply.kind == Kind::Progress || row.terminal_digest.as_ref() == Some(&hash) {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    let now = sqlx::query_scalar::<_, DateTime<Utc>>("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    if row.terminal_digest.is_some() || row.deadline_at <= now {
        return Err(Error::Expired);
    }
    match reply.kind {
        Kind::Progress => {
            let id = enqueue(&mut tx, &row, "remote_agent.progress", text).await?;
            sqlx::query(
                "UPDATE remote_agent_requests SET state='progress',wake_accepted=TRUE,
                         progress_digests=array_append(progress_digests,$2),
                         progress_outbox_ids=array_append(progress_outbox_ids,$3)
                         WHERE request_id=$1",
            )
            .bind(row.request_id)
            .bind(hash)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        Kind::Final => settle(&mut tx, &row, Terminal::Final(text)).await?,
    }
    tx.commit().await?;
    Ok(())
}

pub(super) async fn expire_due(pool: &PgPool) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    let rows: Vec<Locked> = sqlx::query_as(
        "SELECT request_id,origin_channel_id,reply_bot_identity,wake_started_at,wake_accepted,
                deadline_at,state,progress_digests,terminal_digest
         FROM remote_agent_requests WHERE settled_at IS NULL AND
            (deadline_at<=statement_timestamp() OR
             (NOT wake_accepted AND wake_started_at<=statement_timestamp()-INTERVAL '30 seconds'))
         ORDER BY deadline_at,request_id LIMIT 16 FOR UPDATE SKIP LOCKED",
    )
    .fetch_all(&mut *tx)
    .await?;
    for row in &rows {
        let outcome = if row.wake_started_at.is_some() && !row.wake_accepted {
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

pub struct Destination {
    pub channel: u64,
    pub guild: u64,
    pub bot: u64,
    pub nonce: String,
}

pub async fn destination(
    pool: &PgPool,
    id: i64,
    content: &str,
) -> Result<Option<Destination>, Error> {
    let owner: Option<(String, String, String, Uuid, String)> = sqlx::query_as(
        "SELECT origin_channel_id,origin_guild_id,reply_bot_identity,request_id,
                CASE WHEN outbox_id=$1 THEN terminal_digest
                ELSE progress_digests[array_position(progress_outbox_ids,$1)] END
         FROM remote_agent_requests WHERE outbox_id=$1 OR progress_outbox_ids @> ARRAY[$1::bigint]",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some((channel, guild, bot, request, expected)) = owner else {
        return Ok(None);
    };
    if expected != digest(content) {
        return Err(Error::Conflict);
    }
    let parse = |raw: String| {
        raw.parse::<u64>()
            .ok()
            .filter(|x| *x > 0)
            .ok_or(Error::Storage)
    };
    Ok(Some(Destination {
        channel: parse(channel)?,
        guild: parse(guild)?,
        bot: parse(bot)?,
        nonce: format!("ra_{}", &digest(&format!("{request}:{id}"))[..22]),
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::db::test_postgres_db::TestPostgresDb;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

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
    async fn remote_agent_mailbox_settlement_and_leases_pg() {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let register = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let replies = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mailbox = Mailbox {
            home_node: "home".into(),
            register: register.local_addr().unwrap(),
            replies: replies.local_addr().unwrap(),
        };
        let observed = Arc::new(Mutex::new(Vec::<Value>::new()));
        let inbox = observed.clone();
        let requests = Router::new().route(
            "/requests",
            post(move |Json(body): Json<Value>| {
                let inbox = inbox.clone();
                async move {
                    let status = match body["text"].as_str() {
                        Some("reject") => StatusCode::UNPROCESSABLE_ENTITY,
                        Some("uncertain" | "interrupted") => StatusCode::BAD_GATEWAY,
                        _ => StatusCode::ACCEPTED,
                    };
                    inbox.lock().unwrap().push(body);
                    status
                }
            }),
        );
        let driver = tokio::spawn(async move { axum::serve(register, requests).await.unwrap() });
        let server = tokio::spawn(loopback::serve(pool.clone(), mailbox.clone(), replies));
        let new = |id| NewRequest {
            discord_message_id: id,
            origin_guild_id: 10,
            origin_channel_id: 20,
            reply_bot_identity: 30,
            service: "pilot",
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
                "request_id":id,"service":"pilot","text":"the original"
            })]
        );
        assert_eq!(
            receive(
                &pool,
                &foreign,
                Reply {
                    request_id: id,
                    kind: Kind::Final,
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
            callback(id, "final", &"😀".repeat(801))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        for text in ["step a", "step a", "step b"] {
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
            ["step a", "step b", "answer"]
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
        assert_eq!(outcome(&pool, failed).await.0, "registration_failed");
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
        server.abort();
        driver.abort();
        pool.close().await;
        fixture.drop().await;
    }
}
