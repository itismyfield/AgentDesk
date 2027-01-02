use super::{Error, PgPool, Utc, Uuid, store};
use crate::db::decisions::requests::{self, NewRequest, RequestRow};
use crate::db::decisions::work::{WORK_TITLE, digest, target};
pub use crate::db::decisions::work::{allowed, input};
use crate::domain::decision_options::{OptionRow, fits};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Work {
    principal: String,
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Probe {},
    SubmitWork {
        request_id: Uuid,
        agent: String,
        text: String,
    },
    WorkStatus {
        request_id: Uuid,
    },
    WorkResult {
        request_id: Uuid,
    },
}

pub async fn handle(pool: &PgPool, Work { principal, action }: Work) -> Result<Value, Error> {
    let config = crate::config::snapshot().ok_or(Error::Denied)?;
    let remote = &config.remote_agents;
    let ids = remote.inbound.get(&principal).ok_or(Error::Denied)?;
    if ids.is_empty() {
        return Err(Error::Denied);
    }
    let mailbox = remote.mailbox.as_ref().ok_or(Error::Denied)?;
    let mut tx = pool.begin().await?;
    let (id, submit, result) = match action {
        Action::Probe {} => {
            static PRIVATE: std::sync::LazyLock<regex::Regex> =
                std::sync::LazyLock::new(|| regex::Regex::new(r"[/\\\p{C}]|\d{12}").unwrap());
            let candidates: Vec<(String, String)> = sqlx::query_as(
                "SELECT id,coalesce(nullif(trim(name_ko),''),trim(name))
                 FROM agents WHERE id=ANY($1) ORDER BY id",
            )
            .bind(ids)
            .fetch_all(&mut *tx)
            .await?;
            let mut agents = Vec::new();
            for (id, name) in candidates {
                if id.encode_utf16().count() > 128
                    || PRIVATE.is_match(&id)
                    || target(&mut tx, &principal, &id).await?.is_none()
                {
                    continue;
                }
                let mut agent = json!({"id":id});
                if !name.is_empty() && !PRIVATE.is_match(&name) {
                    agent["name"] = json!(name);
                }
                agents.push(agent);
            }
            return Ok(json!({"state":"waiting","agents":agents}));
        }
        Action::SubmitWork {
            request_id,
            agent,
            text,
        } => (request_id, Some((agent, text)), false),
        Action::WorkStatus { request_id } => (request_id, None, false),
        Action::WorkResult { request_id } => (request_id, None, true),
    };
    sqlx::query("SELECT pg_advisory_xact_lock(11422,1)")
        .execute(&mut *tx)
        .await?;
    let held: Option<(String,String,String,String,Option<String>,bool)> = sqlx::query_as(
        "SELECT w.work_owner,r.requester_agent_id,w.input_digest,
            CASE WHEN w.terminal_digest='declined' THEN 'declined' WHEN w.state='registered' THEN 'waiting'
            WHEN w.state='progress' THEN 'running' WHEN w.state='timed_out' THEN 'expired'
            WHEN w.state='final' THEN 'final' ELSE 'failed' END,w.reply_text,
            w.settled_at IS NOT NULL AND w.deadline_at<=clock_timestamp()
         FROM remote_agent_requests w JOIN decision_requests r ON r.request_id=w.work_decision
         WHERE w.request_id=$1 AND (w.request_text IS NOT NULL OR $2) FOR UPDATE OF w")
        .bind(id).bind(submit.is_some()).fetch_optional(&mut *tx).await?;
    if let Some((owner, agent, hash, state, reply, stale)) = held {
        if owner != principal || !allowed(&owner, &agent) {
            return Err(Error::Denied);
        }
        if let Some((requested, text)) = submit
            && (stale || requested != agent || digest(&text) != hash)
        {
            return Err(Error::Conflict);
        }
        let changed=sqlx::query(
            "UPDATE remote_agent_requests SET work_reads=array_append(ARRAY(
                SELECT t FROM unnest(work_reads) t WHERE t>now()-interval '1 minute'),now()),
                collected_at=CASE WHEN $2 AND state='final' THEN coalesce(collected_at,now()) ELSE collected_at END
             WHERE request_id=$1 AND 12 > (SELECT COUNT(*) FROM remote_agent_requests w,
                unnest(w.work_reads) t WHERE w.work_owner=$3 AND t>now()-interval '1 minute')")
            .bind(id).bind(result).bind(&owner).execute(&mut *tx).await?;
        if changed.rows_affected() == 0 {
            return Err(Error::Busy);
        }
        tx.commit().await?;
        return Ok(if result && state == "final" {
            json!({"state":state,"answer":reply})
        } else {
            json!({"state":state})
        });
    }
    let (agent, text) = submit.ok_or(Error::Denied)?;
    let (channel, provider) = target(&mut tx, &principal, &agent)
        .await?
        .ok_or(Error::Denied)?;
    let key = id.to_string();
    let options = ["시작", "거절"].map(|label| OptionRow {
        label: label.into(),
        key: None,
        detail: String::new(),
        recommendation_percent: None,
        recommended: false,
        ends_item: false,
    });
    let display = display(&text);
    static HIDDEN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"[\p{C}\p{M}\p{Zl}\p{Zp}\x60\u{115f}\u{1160}\u{2800}\u{3164}\u{ffa0}&&[^\n]]",
            r"|(?i)\[\s*(?:(?:user|external)\s*[:：]|외부\s*원문\s*(?:시작|끝))",
        ))
        .unwrap()
    });
    if text.trim().is_empty()
        || text.trim() != text
        || text.len() > 8192
        || HIDDEN.is_match(&text)
        || !fits([WORK_TITLE, &agent, &key, &display], &options)
        || crate::utils::redact::redact_known_secrets(&text) != text
    {
        return Err(Error::InvalidInput);
    }
    let busy:bool=sqlx::query_scalar(
        "SELECT COUNT(*) FILTER(WHERE settled_at IS NULL)>0 OR COUNT(*) FILTER(WHERE work_owner=$1 AND accepted_at>now()-interval '1 hour')>=3
            OR COUNT(*) FILTER(WHERE accepted_at>now()-interval '1 hour')>=6
         FROM remote_agent_requests WHERE work_owner IS NOT NULL")
        .bind(&principal).fetch_one(&mut *tx).await?;
    if busy {
        return Err(Error::Busy);
    }
    let digest = digest(&text);
    let due = Utc::now() + chrono::Duration::seconds(600);
    let new = NewRequest {
        agent_id: &agent,
        logical_channel_id: channel,
        target_channel_id: channel,
        request_ref: &key,
        idempotency_key: &key,
        payload_sha256: &digest,
        capability_sha256: "",
        title: WORK_TITLE,
        context: "",
        images: &[],
        uploads: &[],
        options: &options,
        multiple: false,
        record_only: false,
        expires_at: Some(due),
        campaign_wait: None,
        recipient: None,
        stage_run_id: None,
        scope: requests::Scope::Forum,
    };
    let decision = requests::create_on_tx(&mut tx, &new)
        .await?
        .ok_or(Error::Conflict)?;
    sqlx::query("INSERT INTO remote_agent_requests
        (request_id,service,home_node,mailbox,request_text,input_digest,accepted_at,deadline_at,work_owner,work_decision,work_provider)
        VALUES ($1,'gemini',$2,$3,$4,$5,clock_timestamp(),$6,$7,$8,$9)")
        .bind(id).bind(&mailbox.home_node).bind(store::endpoint(mailbox)).bind(text).bind(digest)
        .bind(due).bind(principal).bind(decision).bind(provider).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"state":"waiting"}))
}

pub async fn announce(pool: &PgPool, request: &RequestRow) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    let id = request.request_id;
    let row:Option<(String,String,String)>=sqlx::query_as(
        "SELECT f.guild_id,p.forum_thread_id,w.work_provider FROM remote_agent_requests w
         JOIN decision_publications p ON p.request_id=w.work_decision JOIN decision_forums f USING(forum_id)
         WHERE w.work_decision=$1 AND w.work_link IS NULL AND p.state='disabled' FOR UPDATE OF w")
        .bind(id).fetch_optional(&mut *tx).await?;
    if let Some((guild, thread, bot)) = row {
        let link = format!("{WORK_TITLE} · <https://discord.com/channels/{guild}/{thread}>");
        let outbox = store::queue(
            &mut tx,
            (&request.logical_channel_id, &bot),
            &format!("decision:{id}"),
            "decision.external",
            &link,
        )
        .await?;
        sqlx::query("UPDATE remote_agent_requests SET work_link=$2 WHERE work_decision=$1")
            .bind(id)
            .bind(outbox)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    Ok(())
}

pub fn display(text: &str) -> String {
    format!("```\n{text}\n```")
}

pub type Pending = (Uuid, String, String, String, Option<String>, Option<String>);

pub async fn pending(pool: &PgPool) -> Result<Option<Pending>, sqlx::Error> {
    sqlx::query_as(
        "SELECT r.request_id,r.requester_agent_id,r.target_channel_id,w.work_provider,e.origin,a.state
         FROM remote_agent_requests w JOIN decision_requests r ON r.request_id=w.work_decision
         LEFT JOIN decision_input_events e ON e.request_id=r.request_id AND e.kind='selection'
         LEFT JOIN decision_delivery_attempts a ON a.event_id=e.event_id
         WHERE w.work_owner IS NOT NULL AND w.settled_at IS NULL")
        .fetch_optional(pool).await
}

pub async fn close(
    tx: &mut Transaction<'_, Postgres>,
    decision: Uuid,
    state: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE remote_agent_requests SET state=$2,terminal_digest=$2,settled_at=now()
            WHERE work_decision=$1 AND state='registered'",
    )
    .bind(decision)
    .bind(state)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn finish(
    pool: &PgPool,
    decision: Uuid,
    answer: Option<String>,
) -> Result<(), sqlx::Error> {
    let digest = blake3::hash(answer.as_deref().unwrap_or("").as_bytes())
        .to_hex()
        .to_string();
    sqlx::query("UPDATE remote_agent_requests SET reply_text=$2,terminal_digest=$3,settled_at=clock_timestamp(),
        state=CASE WHEN $2::text IS NULL THEN 'registration_failed' ELSE 'final' END
        WHERE work_decision=$1 AND state='progress'")
        .bind(decision).bind(answer).bind(digest).execute(pool).await?;
    Ok(())
}
