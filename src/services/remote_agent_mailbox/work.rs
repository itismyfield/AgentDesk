use super::{Error, PgPool, Utc, Uuid, store};
use crate::db::decisions::requests::{self, NewRequest, RequestRow};
use crate::domain::decision_options::{OptionRow, fits};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};

const WORK_TITLE: &str = "외부 요청 · Gemini";

fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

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

async fn target(tx: &mut Transaction<'_, Postgres>, agent: &str) -> Result<(u64, String), Error> {
    let bindings = crate::db::agents::load_agent_channel_bindings_on(&mut **tx, agent)
        .await?
        .ok_or(Error::Denied)?;
    let resolve = crate::config::channel_snowflake;
    let channel = bindings
        .primary_channel()
        .as_deref()
        .and_then(resolve)
        .filter(|c| !crate::config::remote_agents::blocks_local(*c, None))
        .ok_or(Error::Denied)?;
    let provider = bindings
        .provider_for_channel(|id| resolve(id) == Some(channel))
        .ok_or(Error::Denied)?;
    Ok((channel, provider.as_str().to_string()))
}

pub fn allowed(owner: &str, agent: &str) -> bool {
    crate::config::snapshot().is_some_and(|c| {
        c.remote_agents
            .inbound
            .get(owner)
            .is_some_and(|ids| ids.iter().any(|id| id == agent))
    })
}

pub async fn handle(pool: &PgPool, Work { principal, action }: Work) -> Result<Value, Error> {
    let config = crate::config::snapshot().ok_or(Error::Denied)?;
    let remote = &config.remote_agents;
    let mailbox = remote
        .mailbox
        .as_ref()
        .filter(|_| {
            remote
                .inbound
                .get(&principal)
                .is_some_and(|a| !a.is_empty())
        })
        .ok_or(Error::Denied)?;
    let (id, submit, result) = match action {
        Action::Probe {} => return Ok(json!({"state":"waiting"})),
        Action::SubmitWork {
            request_id,
            agent,
            text,
        } => (request_id, Some((agent, text)), false),
        Action::WorkStatus { request_id } => (request_id, None, false),
        Action::WorkResult { request_id } => (request_id, None, true),
    };
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(11422,1)")
        .execute(&mut *tx)
        .await?;
    let held: Option<(String,String,String,String,Option<String>)> = sqlx::query_as(
        "SELECT w.work_owner,r.requester_agent_id,w.input_digest,
            CASE WHEN w.terminal_digest='declined' THEN 'declined' WHEN w.state='registered' THEN 'waiting'
            WHEN w.state='progress' THEN 'running' WHEN w.state='timed_out' THEN 'expired'
            WHEN w.state='final' THEN 'final' ELSE 'failed' END,w.reply_text
         FROM remote_agent_requests w JOIN decision_requests r ON r.request_id=w.work_decision
         WHERE w.request_id=$1 AND w.request_text IS NOT NULL FOR UPDATE OF w")
        .bind(id).fetch_optional(&mut *tx).await?;
    if let Some((owner, agent, hash, state, reply)) = held {
        if owner != principal || !allowed(&owner, &agent) {
            return Err(Error::Denied);
        }
        if let Some((requested, text)) = submit {
            if requested != agent || digest(&text) != hash {
                return Err(Error::Conflict);
            }
            return Ok(json!({"state":state}));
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
    if !allowed(&principal, &agent) {
        return Err(Error::Denied);
    }
    let (channel, provider) = target(&mut tx, &agent).await?;
    let key = id.to_string();
    let options = ["시작", "거절"].map(|label| OptionRow {
        label: label.into(),
        key: None,
        detail: String::new(),
        recommendation_percent: None,
        recommended: false,
    });
    let display = display(&text);
    let hidden =
        regex::Regex::new(r"[\p{C}\p{M}\p{Zl}\p{Zp}\x60\u{115f}\u{1160}\u{2800}\u{3164}\u{ffa0}]")
            .unwrap();
    if text.trim().is_empty()
        || text.trim() != text
        || text.len() > 8192
        || hidden.is_match(&text.replace('\n', ""))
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

pub fn input(text: &str) -> String {
    format!("[{WORK_TITLE}]\n{text}")
}

pub async fn choose(
    tx: &mut Transaction<'_, Postgres>,
    request: &RequestRow,
    picks: Option<&[i16]>,
    text: &str,
) -> Result<bool, sqlx::Error> {
    let start = match picks {
        Some([1]) if text == input(&request.context) => true,
        Some([2]) => false,
        _ => return Ok(false),
    };
    if start {
        let Some(owner) = &request.work_owner else {
            return Ok(false);
        };
        if !allowed(owner, &request.agent_id) {
            return Ok(false);
        }
        let Ok((channel, provider)) = target(tx, &request.agent_id).await else {
            return Ok(false);
        };
        if request.logical_channel_id != channel.to_string()
            || request.target_channel_id != request.logical_channel_id
            || request.work_provider.as_ref() != Some(&provider)
        {
            return Ok(false);
        }
    }
    let id = request.request_id;
    let changed=sqlx::query("UPDATE remote_agent_requests w SET
        state=CASE WHEN $2 THEN 'progress' ELSE 'registration_failed' END,
        settled_at=CASE WHEN $2 THEN NULL ELSE clock_timestamp() END,
        terminal_digest=CASE WHEN $2 THEN NULL ELSE 'declined' END
        FROM decision_requests r WHERE w.work_decision=$1 AND r.request_id=$1 AND w.state='registered'
        AND w.deadline_at>clock_timestamp() AND r.expires_at>clock_timestamp()
        AND w.request_text=$3 AND w.input_digest=$4 AND r.payload_sha256=$4
        AND w.work_owner=$5 AND w.work_provider=$6 AND r.requester_agent_id=$7
        AND r.logical_channel_id=$8 AND r.target_channel_id=$8")
        .bind(id).bind(start).bind(&request.context).bind(digest(&request.context))
        .bind(&request.work_owner).bind(&request.work_provider).bind(&request.agent_id)
        .bind(&request.logical_channel_id).execute(&mut **tx).await?;
    Ok(changed.rows_affected() == 1)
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
