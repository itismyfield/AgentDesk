use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{Error, PgPool};

#[derive(sqlx::FromRow)]
pub struct Listed {
    pub card_token: String,
    pub agent_id: String,
    pub provider: String,
    pub parent: i64,
    pub mark: String,
}

#[derive(sqlx::FromRow)]
pub struct AppCard {
    pub card_token: String,
    pub agent_id: String,
    pub provider: String,
    pub parent: i64,
    pub mark: String,
    pub channel_id: i64,
    pub card_message_id: i64,
    pub kind: String,
    pub question: Option<String>,
    pub snapshot: Value,
    pub original_snapshot: Option<Value>,
    pub revision: i64,
    pub state: String,
    pub refused: Option<String>,
    pub answered_by: Option<String>,
    pub answer: Option<String>,
    pub answer_request: Option<String>,
    pub answerable_until: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

macro_rules! listed {
    () => {
        "card_token,agent_id,provider,COALESCE(parent_channel_id,channel_id) AS parent,
         md5(concat_ws('|',revision,status,delivery_state,answer_request,pending_payload->>'refused',
             answerable_until,answerable_until<=now())) AS mark"
    };
}

pub async fn newest(pool: &PgPool, shown: impl Fn(&Listed) -> bool) -> Result<Vec<Listed>, Error> {
    let sql = concat!(
        "SELECT ",
        listed!(),
        " FROM discord_chat_cards WHERE kind IS NOT NULL ORDER BY created_at DESC,card_token LIMIT $1"
    );
    let mut limit = 100_i64;
    loop {
        let mut rows: Vec<Listed> = sqlx::query_as(sql).bind(limit).fetch_all(pool).await?;
        let all = (rows.len() as i64) < limit;
        rows.retain(&shown);
        if all || rows.len() >= 100 {
            rows.truncate(100);
            return Ok(rows);
        }
        limit *= 10;
    }
}

pub async fn read(pool: &PgPool, tokens: &[&str]) -> Result<Vec<AppCard>, Error> {
    let sql = concat!(
        "SELECT ",
        listed!(),
        ",channel_id,card_message_id,kind,question,snapshot,original_snapshot,revision,
         CASE WHEN delivery_state='pending' THEN 'sending' WHEN delivery_state='unknown' THEN 'unknown'
              WHEN status='closed' AND delivery_state='confirmed' THEN 'answered'
              WHEN status='closed' OR expires_at<=now() THEN 'withdrawn' WHEN kind='view' THEN 'view'
              WHEN answerable_until<=now() THEN 'expired' ELSE 'open' END AS state,
         pending_payload->>'refused' AS refused,answered_by,pending_payload->>'text' AS answer,
         answer_request,answerable_until,created_at
         FROM discord_chat_cards WHERE kind IS NOT NULL AND card_token=ANY($1)
         ORDER BY created_at DESC,card_token"
    );
    sqlx::query_as(sql).bind(tokens).fetch_all(pool).await
}

pub async fn reconcile(pool: &PgPool, provider: &str) -> Result<(), Error> {
    sqlx::query(
        "WITH unstarted AS (
           DELETE FROM imsg_reply_obligations o USING discord_chat_cards c
           WHERE o.origin_id=c.pending_origin AND c.provider=$1 AND c.delivery_state IN ('pending','unknown')
             AND o.admission='admitting' AND o.execution='reserved' AND o.opened_at<now()-interval '2 minutes'
           RETURNING o.origin_id)
         UPDATE discord_chat_cards SET displayed_revision=LEAST(displayed_revision,revision-1),
           delivery_state=CASE WHEN status='active' THEN 'pending' ELSE 'idle' END
         WHERE pending_origin IN (SELECT origin_id FROM unstarted)",
    )
    .bind(provider)
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE discord_chat_cards c SET displayed_revision=LEAST(c.displayed_revision,c.revision-1),
           delivery_state=CASE WHEN started.done THEN 'confirmed' WHEN started.refused THEN 'pending' ELSE 'unknown' END,
           status=CASE WHEN started.done AND c.pending_payload->>'oneShot'='true' THEN 'closed' ELSE c.status END
         FROM (SELECT o.origin_id,o.admission='admitted' AND o.delivery_confirmed IS TRUE
                 OR EXISTS(SELECT FROM turns t WHERE t.consumed_origin_ids @> ARRAY[o.origin_id])
                 OR EXISTS(SELECT FROM turns_archive t WHERE t.consumed_origin_ids @> ARRAY[o.origin_id]) AS done,
                 o.admission='refused' AS refused
               FROM imsg_reply_obligations o JOIN discord_chat_cards p ON p.pending_origin=o.origin_id
               WHERE p.provider=$1 AND p.delivery_state IN ('pending','unknown') AND o.execution='started'
                 AND o.opened_at<now()-interval '2 minutes') started
         WHERE c.pending_origin=started.origin_id AND c.delivery_state IN ('pending','unknown')
           AND (started.done OR c.delivery_state=CASE WHEN started.refused THEN 'unknown' ELSE 'pending' END)",
    )
    .bind(provider)
    .execute(pool)
    .await
    .map(drop)
}
