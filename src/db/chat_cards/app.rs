use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{Error, PgPool};

pub type Cursor = (DateTime<Utc>, String);
pub const LIST_LIMIT: usize = 100;

#[derive(sqlx::FromRow)]
pub struct Listed {
    pub card_token: String,
    pub agent_id: String,
    pub provider: String,
    pub parent: i64,
    pub mark: String,
    pub created_at: DateTime<Utc>,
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
    pub after_turn_id: Option<String>,
    #[sqlx(skip)]
    pub tool_question: bool,
    #[sqlx(skip)]
    pub asks: Option<&'static str>,
    #[sqlx(skip)]
    pub ended_reason: Option<&'static str>,
}

impl AppCard {
    pub fn listed(&self) -> Listed {
        Listed {
            card_token: self.card_token.clone(),
            agent_id: self.agent_id.clone(),
            provider: self.provider.clone(),
            parent: self.parent,
            mark: self.mark.clone(),
            created_at: self.created_at,
        }
    }
}

macro_rules! listed {
    () => {
        "card_token,agent_id,provider,COALESCE(parent_channel_id,channel_id) AS parent,
         md5(concat_ws('|',revision,status,delivery_state,answer_request,pending_payload->>'refused',
             answerable_until,answerable_until<=now())) AS mark,created_at"
    };
}

pub async fn newest(
    pool: &PgPool,
    after: Option<&Cursor>,
    shown: impl Fn(&Listed) -> bool,
) -> Result<Vec<Listed>, Error> {
    let sql = concat!(
        "SELECT ",
        listed!(),
        " FROM discord_chat_cards WHERE kind IS NOT NULL
          AND ($1::timestamptz IS NULL OR created_at<$1 OR (created_at=$1 AND card_token>$2))
          ORDER BY created_at DESC,card_token LIMIT $3"
    );
    let mut position = after.cloned();
    let mut visible = Vec::new();
    loop {
        let rows: Vec<Listed> = sqlx::query_as(sql)
            .bind(position.as_ref().map(|p| p.0))
            .bind(position.as_ref().map(|p| p.1.as_str()))
            .bind(LIST_LIMIT as i64)
            .fetch_all(pool)
            .await?;
        let exhausted = rows.len() < LIST_LIMIT;
        position = rows
            .last()
            .map(|row| (row.created_at, row.card_token.clone()));
        visible.extend(
            rows.into_iter()
                .filter(&shown)
                .take(LIST_LIMIT + 1 - visible.len()),
        );
        if exhausted || visible.len() > LIST_LIMIT {
            return Ok(visible);
        }
    }
}

pub async fn read(pool: &PgPool, tokens: &[&str]) -> Result<Vec<AppCard>, Error> {
    let sql = concat!(
        "SELECT ",
        listed!(),
        ",channel_id,card_message_id,kind,question,snapshot,original_snapshot,revision,
         CASE WHEN delivery_state='pending' THEN 'sending' WHEN delivery_state='unknown' THEN 'unknown'
              WHEN status='closed' AND delivery_state='confirmed' THEN 'answered'
              WHEN status='closed' THEN 'withdrawn' WHEN kind='view' THEN 'view'
              WHEN answerable_until<=now() THEN 'expired' WHEN expires_at<=now() THEN 'withdrawn' ELSE 'open' END AS state,
         pending_payload->>'refused' AS refused,answered_by,pending_payload->>'text' AS answer,
         answer_request,answerable_until,after_turn_id
         FROM discord_chat_cards WHERE kind IS NOT NULL AND card_token=ANY($1)
         ORDER BY created_at DESC,card_token"
    );
    sqlx::query_as(sql).bind(tokens).fetch_all(pool).await
}

pub async fn reconcile(pool: &PgPool, provider: &str) -> Result<(), Error> {
    sqlx::query(
        "UPDATE discord_chat_cards c SET displayed_revision=LEAST(c.displayed_revision,c.revision-1),
           delivery_state=CASE WHEN started.done THEN 'confirmed' WHEN started.answered THEN 'pending' ELSE 'unknown' END,
           status=CASE WHEN started.done AND (
              c.pending_payload->>'oneShot'='true' OR c.answerable_until<=now() OR
              c.card_token LIKE 'a1157e12a1157e12%' AND EXISTS(
                SELECT FROM kv_meta WHERE setting_name='answer_cutoff' AND scope_key=c.channel_id::text
                AND value::timestamptz>(c.snapshot#>>'{createSurface,dataModel,start}')::timestamptz))
              THEN 'closed' ELSE c.status END,
           expires_at=CASE WHEN started.done AND c.answerable_until IS NOT NULL
              THEN CASE WHEN c.answerable_until>now() THEN c.answerable_until ELSE now()+interval '24 hours' END
              ELSE c.expires_at END
         FROM (SELECT o.origin_id,o.admission='admitted' AND o.delivery_confirmed IS TRUE
                 OR EXISTS(SELECT FROM turns t WHERE t.consumed_origin_ids @> ARRAY[o.origin_id])
                 OR EXISTS(SELECT FROM turns_archive t WHERE t.consumed_origin_ids @> ARRAY[o.origin_id]) AS done,
                 o.admission='refused' OR COALESCE(o.admission_result ? 'pending_audit',FALSE) AS answered
               FROM imsg_reply_obligations o JOIN discord_chat_cards p ON p.pending_origin=o.origin_id
               WHERE p.provider=$1 AND p.delivery_state IN ('pending','unknown') AND o.execution='started'
                 AND o.opened_at<now()-interval '2 minutes') started
         WHERE c.pending_origin=started.origin_id AND c.delivery_state IN ('pending','unknown')
           AND (started.done OR c.delivery_state=CASE WHEN started.answered THEN 'unknown' ELSE 'pending' END)",
    )
    .bind(provider)
    .execute(pool)
    .await
    .map(drop)
}
