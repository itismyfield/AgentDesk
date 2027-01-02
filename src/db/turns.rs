use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, postgres::PgQueryResult};

use crate::db::normalized_opt;
use crate::db::timestamps::parse_timestamp;
pub use crate::domain::token_usage::TurnTokenUsage;

#[cfg(all(test, unix))]
#[path = "turns/timestamp_tests.rs"]
mod timestamp_tests;

#[derive(Debug, Clone)]
pub struct PersistTurnOwned {
    pub turn_id: String,
    pub session_key: Option<String>,
    pub thread_id: Option<String>,
    pub thread_title: Option<String>,
    pub channel_id: String,
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub session_id: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub token_usage: TurnTokenUsage,
}

pub fn completed_duration_ms(
    started_at: &str,
    closed_at: chrono::DateTime<chrono::Utc>,
) -> Option<i64> {
    let started = parse_timestamp(started_at).ok()?;
    (closed_at >= started).then(|| (closed_at - started).num_milliseconds())
}

pub async fn complete_native_metadata(
    pool: &PgPool,
    entry: &PersistTurnOwned,
    outcome: TerminalOutcome,
) -> Result<Option<Option<String>>> {
    let session_id = normalized_opt(entry.session_id.as_deref())
        .ok_or_else(|| anyhow!("native metadata requires a provider session"))?;
    let provider = normalized_opt(entry.provider.as_deref())
        .ok_or_else(|| anyhow!("native metadata requires a provider"))?;
    let started = parse_timestamp(
        entry
            .started_at
            .as_deref()
            .ok_or_else(|| anyhow!("native metadata requires a start"))?,
    )?;
    let finished = normalized_opt(entry.finished_at.as_deref())
        .map(|value| parse_timestamp(&value))
        .transpose()?
        .filter(|closed| *closed >= started);
    let duration = finished.map(|closed| (closed - started).num_milliseconds());
    Ok(sqlx::query_scalar::<_, Option<String>>(
        "UPDATE turns SET
            session_id = $6,
            agent_id = COALESCE(agent_id, $7),
            thread_title = COALESCE(thread_title, $8),
            finished_at = COALESCE($9, finished_at),
            duration_ms = COALESCE($10, duration_ms),
            input_tokens = CASE WHEN input_tokens = 0 THEN $11 ELSE input_tokens END,
            cache_create_tokens = CASE WHEN cache_create_tokens = 0 THEN $12 ELSE cache_create_tokens END,
            cache_read_tokens = CASE WHEN cache_read_tokens = 0 THEN $13 ELSE cache_read_tokens END,
            output_tokens = CASE WHEN output_tokens = 0 THEN $14 ELSE output_tokens END
         WHERE turn_id = $1 AND channel_id = $2 AND provider = $3
           AND session_key IS NOT DISTINCT FROM $4
           AND thread_id IS NOT DISTINCT FROM $5
           AND started_at = $15 AND terminal_outcome = $16
           AND terminal_confirmed_at IS NOT NULL AND session_id IS NULL
         RETURNING agent_id",
    )
    .bind(entry.turn_id.trim())
    .bind(entry.channel_id.trim())
    .bind(provider)
    .bind(normalized_opt(entry.session_key.as_deref()))
    .bind(normalized_opt(entry.thread_id.as_deref()))
    .bind(session_id)
    .bind(normalized_opt(entry.agent_id.as_deref()))
    .bind(normalized_opt(entry.thread_title.as_deref()))
    .bind(finished)
    .bind(duration)
    .bind(u64_to_i64(entry.token_usage.input_tokens))
    .bind(u64_to_i64(entry.token_usage.cache_create_tokens))
    .bind(u64_to_i64(entry.token_usage.cache_read_tokens))
    .bind(u64_to_i64(entry.token_usage.output_tokens))
    .bind(started)
    .bind(outcome.as_str())
    .fetch_optional(pool)
    .await?)
}

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum TerminalOutcome {
        Completed => "completed",
        Cancelled => "cancelled",
        Failed => "failed",
        Empty => "empty",
    }
    pub fn as_str(self) -> &'static str
);

pub struct TurnReceipt<'a> {
    pub turn_id: &'a str,
    pub channel_id: &'a str,
    pub agent_id: Option<&'a str>,
    pub provider: &'a str,
    pub session_key: Option<&'a str>,
    pub started_at: Option<&'a str>,
    pub consumed_origin_ids: &'a [String],
    pub outcome: TerminalOutcome,
    pub confirmed_at: chrono::DateTime<chrono::Utc>,
}

#[cfg(any(test, feature = "test-support"))]
pub use crate::db::dispatch_test_db::record_turn_receipt;

#[cfg(unix)]
pub async fn record_native_turn_receipt(
    pool: &PgPool,
    receipt: &TurnReceipt<'_>,
    usage: Option<TurnTokenUsage>,
    thread: Option<u64>,
) -> Result<()> {
    let mut conn = pool.acquire().await?;
    record_turn_receipt_checked(&mut conn, receipt, true, usage, thread).await
}

pub(crate) async fn record_turn_receipt_checked(
    conn: &mut sqlx::PgConnection,
    receipt: &TurnReceipt<'_>,
    exact: bool,
    usage: Option<TurnTokenUsage>,
    thread: Option<u64>,
) -> Result<()> {
    let turn_id = receipt.turn_id.trim();
    let channel_id = receipt.channel_id.trim();
    if turn_id.is_empty() || channel_id.is_empty() {
        return Err(anyhow!("turn receipt needs a turn_id and a channel_id"));
    }
    let session_key = normalized_opt(receipt.session_key);
    let started_at =
        normalized_opt(receipt.started_at).and_then(|value| parse_timestamp(&value).ok());
    if exact && started_at.is_none() {
        return Err(anyhow!("native turn receipt lacks start identity"));
    }
    let started_at = started_at.unwrap_or(receipt.confirmed_at);
    let written = sqlx::query(
        "INSERT INTO turns (
            turn_id, session_key, channel_id, agent_id, provider, started_at, finished_at,
            consumed_origin_ids, terminal_outcome, terminal_confirmed_at,
            input_tokens, cache_create_tokens, cache_read_tokens, output_tokens, thread_id
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $7,
                   COALESCE($11::bigint, 0), COALESCE($12::bigint, 0), COALESCE($13::bigint, 0), COALESCE($14::bigint, 0), $15)
         ON CONFLICT(turn_id) DO UPDATE SET
            thread_id = COALESCE(turns.thread_id, EXCLUDED.thread_id),
            channel_id = CASE WHEN turns.started_at IS NULL THEN EXCLUDED.channel_id ELSE turns.channel_id END,
            session_key = CASE WHEN turns.started_at IS NULL THEN COALESCE(EXCLUDED.session_key, turns.session_key) ELSE turns.session_key END,
            agent_id = CASE WHEN turns.started_at IS NULL THEN COALESCE(EXCLUDED.agent_id, turns.agent_id) ELSE turns.agent_id END,
            provider = CASE WHEN turns.started_at IS NULL THEN EXCLUDED.provider ELSE turns.provider END,
            consumed_origin_ids = CASE WHEN $10
                AND turns.terminal_outcome <> EXCLUDED.terminal_outcome
                AND EXCLUDED.terminal_outcome <> 'completed'
            THEN turns.consumed_origin_ids ELSE ARRAY(
                SELECT DISTINCT origin
                FROM unnest(turns.consumed_origin_ids || EXCLUDED.consumed_origin_ids) AS origin
                ORDER BY origin
            ) END,
            started_at = CASE WHEN turns.started_at IS NULL OR $10 AND turns.terminal_outcome IS NULL
                AND turns.session_key IS NOT DISTINCT FROM EXCLUDED.session_key
                THEN EXCLUDED.started_at ELSE turns.started_at END,
            finished_at = CASE WHEN turns.started_at IS NULL OR $10 AND turns.terminal_outcome IS NULL
                THEN EXCLUDED.finished_at ELSE turns.finished_at END,
            input_tokens = CASE WHEN turns.terminal_outcome IS NULL THEN COALESCE($11, turns.input_tokens) ELSE turns.input_tokens END,
            cache_create_tokens = CASE WHEN turns.terminal_outcome IS NULL THEN COALESCE($12, turns.cache_create_tokens) ELSE turns.cache_create_tokens END,
            cache_read_tokens = CASE WHEN turns.terminal_outcome IS NULL THEN COALESCE($13, turns.cache_read_tokens) ELSE turns.cache_read_tokens END,
            output_tokens = CASE WHEN turns.terminal_outcome IS NULL THEN COALESCE($14, turns.output_tokens) ELSE turns.output_tokens END,
            terminal_outcome = COALESCE(turns.terminal_outcome, EXCLUDED.terminal_outcome),
            terminal_confirmed_at =
                COALESCE(turns.terminal_confirmed_at, EXCLUDED.terminal_confirmed_at)
         WHERE NOT $10::boolean OR (turns.started_at IS NULL AND
            (turns.provider IS NULL OR turns.provider = EXCLUDED.provider) AND
            (turns.channel_id IS NULL OR turns.channel_id = COALESCE(EXCLUDED.thread_id, EXCLUDED.channel_id))
         ) OR (
            turns.provider = EXCLUDED.provider AND turns.channel_id = EXCLUDED.channel_id
         )",
    )
    .bind(turn_id)
    .bind(&session_key)
    .bind(channel_id)
    .bind(normalized_opt(receipt.agent_id))
    .bind(receipt.provider)
    .bind(started_at)
    .bind(receipt.confirmed_at)
    .bind(receipt.consumed_origin_ids)
    .bind(receipt.outcome.as_str())
    .bind(exact)
    .bind(usage.map(|v| u64_to_i64(v.input_tokens)))
    .bind(usage.map(|v| u64_to_i64(v.cache_create_tokens)))
    .bind(usage.map(|v| u64_to_i64(v.cache_read_tokens)))
    .bind(usage.map(|v| u64_to_i64(v.output_tokens)))
    .bind(thread.map(|id| id.to_string()))
    .execute(conn)
    .await
    .map_err(|e| anyhow!("persist turn receipt failed: {e}"))?;
    if exact && written.rows_affected() == 0 {
        return Err(anyhow!(
            "native turn receipt conflicts with stored execution"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, sqlx::FromRow)]
pub struct TurnMeasurement {
    pub finished_at: chrono::DateTime<chrono::Utc>,
    pub duration_ms: Option<i64>,
    pub first: bool,
}

pub async fn measure_turn_receipt(
    conn: &mut sqlx::PgConnection,
    receipt: &TurnReceipt<'_>,
) -> Result<Option<TurnMeasurement>, sqlx::Error> {
    sqlx::query_as(
        "WITH archived AS (
            SELECT finished_at, duration_ms FROM turns_archive WHERE turn_id = $1
         )
         UPDATE turns SET duration_ms = COALESCE(
                (SELECT duration_ms FROM archived),
                CASE WHEN terminal_confirmed_at IS DISTINCT FROM $3 THEN duration_ms END,
                FLOOR(GREATEST(0, EXTRACT(EPOCH FROM finished_at - started_at) * 1000))::BIGINT)
          WHERE turn_id = $1 AND terminal_outcome = $2
         RETURNING COALESCE((SELECT finished_at FROM archived), finished_at) AS finished_at,
                   duration_ms,
                   terminal_confirmed_at = $3 AND NOT EXISTS(SELECT 1 FROM archived) AS first",
    )
    .bind(receipt.turn_id)
    .bind(receipt.outcome.as_str())
    .bind(receipt.confirmed_at)
    .fetch_optional(conn)
    .await
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct OriginReceipt {
    pub consumed_origin_ids: Vec<String>,
    pub provider: Option<String>,
    pub turn_id: String,
    pub channel_id: String,
    pub terminal_outcome: String,
    pub retained_reason: Option<String>,
    pub terminal_confirmed_at: chrono::DateTime<chrono::Utc>,
}

impl OriginReceipt {
    pub async fn failed_before_start<'e>(
        &self,
        db: impl sqlx::PgExecutor<'e>,
    ) -> sqlx::Result<bool> {
        if self.terminal_outcome != TerminalOutcome::Failed.as_str() {
            return Ok(false);
        }
        if self.retained_reason.is_some() {
            return Ok(true);
        }
        sqlx::query_scalar(
            "SELECT COALESCE(bool_and(started_at = $2 AND finished_at = $2
                AND session_key IS NULL AND duration_ms IS NULL AND output_tokens = 0), false)
             FROM (
                SELECT started_at, finished_at, session_key, duration_ms, output_tokens
                  FROM turns WHERE turn_id = $1
                UNION ALL
                SELECT started_at, finished_at, session_key, duration_ms, output_tokens
                  FROM turns_archive WHERE turn_id = $1
             ) receipts",
        )
        .bind(&self.turn_id)
        .bind(self.terminal_confirmed_at)
        .fetch_one(db)
        .await
    }
}

pub async fn find_origin_receipt<'e>(
    pool: impl sqlx::PgExecutor<'e>,
    origin_id: &str,
    agent_id: &str,
    channel_ids: &[String],
) -> sqlx::Result<Option<OriginReceipt>> {
    origin_receipt(pool, origin_id, agent_id, channel_ids, false).await
}

pub async fn find_agent_input_receipt(
    pool: &PgPool,
    origin_id: &str,
    agent_id: &str,
    channel_ids: &[String],
) -> Result<Option<OriginReceipt>> {
    origin_receipt(pool, origin_id, agent_id, channel_ids, true)
        .await
        .map_err(|e| anyhow!("read turn receipt failed: {e}"))
}

async fn origin_receipt<'e>(
    pool: impl sqlx::PgExecutor<'e>,
    origin_id: &str,
    agent_id: &str,
    channel_ids: &[String],
    require_matching_scope: bool,
) -> sqlx::Result<Option<OriginReceipt>> {
    sqlx::query_as(
        "SELECT consumed_origin_ids, turn_id, COALESCE(thread_id, channel_id) AS channel_id, provider, terminal_outcome, terminal_confirmed_at, retained_reason FROM (
            SELECT consumed_origin_ids, turn_id, channel_id, thread_id, agent_id, provider, terminal_outcome, terminal_confirmed_at, retained_reason, 0 AS tier
            FROM turns WHERE consumed_origin_ids @> ARRAY[$1]::TEXT[]
            UNION ALL
            SELECT consumed_origin_ids, turn_id, channel_id, thread_id, agent_id, provider, terminal_outcome, terminal_confirmed_at, retained_reason, 1 AS tier
            FROM turns_archive WHERE consumed_origin_ids @> ARRAY[$1]::TEXT[]
         ) found
         WHERE terminal_outcome IS NOT NULL AND (agent_id = NULLIF($2, '') OR ARRAY[COALESCE(thread_id, channel_id), CASE WHEN $2 <> '' THEN channel_id END] && $3::text[])
           AND (NOT $4 OR ((agent_id IS NULL OR $2 = '' OR agent_id = $2) AND
                           (cardinality($3::text[]) = 0 OR ARRAY[COALESCE(thread_id, channel_id), CASE WHEN $2 <> '' THEN channel_id END] && $3::text[])))
         ORDER BY COALESCE(thread_id, channel_id) = ANY($3) DESC, terminal_confirmed_at, tier
         LIMIT 1",
    )
    .bind(origin_id)
    .bind(agent_id)
    .bind(channel_ids)
    .bind(require_matching_scope)
    .fetch_optional(pool)
    .await
}

pub async fn archive_turns(pool: &PgPool, days: i32) -> Result<(PgQueryResult, PgQueryResult)> {
    let mut tx = pool.begin().await?;

    let archived = sqlx::query(
        "INSERT INTO turns_archive \
             (turn_id, session_key, thread_id, thread_title, channel_id, agent_id, \
              provider, session_id, dispatch_id, started_at, finished_at, duration_ms, \
              input_tokens, cache_create_tokens, cache_read_tokens, output_tokens, created_at, \
              consumed_origin_ids, terminal_outcome, terminal_confirmed_at, retained_reason) \
         SELECT t.turn_id, t.session_key, t.thread_id, t.thread_title, t.channel_id, \
                t.agent_id, t.provider, t.session_id, t.dispatch_id, t.started_at, \
                t.finished_at, t.duration_ms, t.input_tokens, t.cache_create_tokens, \
                t.cache_read_tokens, t.output_tokens, t.created_at, \
                t.consumed_origin_ids, t.terminal_outcome, t.terminal_confirmed_at, t.retained_reason \
         FROM turns t \
         WHERE t.finished_at < NOW() - ($1::INT || ' days')::INTERVAL \
           AND NOT EXISTS ( \
               SELECT 1 FROM turns_archive a WHERE a.turn_id = t.turn_id \
           ) FOR UPDATE",
    )
    .bind(days)
    .execute(&mut *tx)
    .await?;

    let deleted = sqlx::query(
        "DELETE FROM turns t \
         WHERE t.finished_at < NOW() - ($1::INT || ' days')::INTERVAL \
           AND EXISTS ( \
               SELECT 1 FROM turns_archive a WHERE a.turn_id = t.turn_id \
           )",
    )
    .bind(days)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok((archived, deleted))
}

pub async fn expire_archive(pool: &PgPool) -> Result<PgQueryResult, sqlx::Error> {
    const DAYS: i32 = 365;
    sqlx::query("DELETE FROM turns_archive WHERE finished_at < NOW() - make_interval(days => $1)")
        .bind(DAYS)
        .execute(pool)
        .await
}

pub async fn turn_completed(pool: &PgPool, turn_id: &str) -> Result<bool> {
    Ok(!find_completed_turn_ids(pool, &[turn_id], true)
        .await?
        .is_empty())
}

pub async fn delivered_discord_turn_ids(pool: &PgPool, turn_ids: &[&str]) -> Result<Vec<String>> {
    find_completed_turn_ids(pool, turn_ids, false).await
}

async fn find_completed_turn_ids(
    pool: &PgPool,
    turn_ids: &[&str],
    include_execution_terminal: bool,
) -> Result<Vec<String>> {
    let markers: Vec<_> = turn_ids.iter().map(|id| delivery_origin(id)).collect();
    sqlx::query_scalar(
        "WITH requested AS (
            SELECT * FROM unnest($1::TEXT[], $2::TEXT[]) AS input(turn_id, marker)
         ), proven AS (
            SELECT unnest(consumed_origin_ids) AS marker FROM turns
             WHERE consumed_origin_ids && $2
            UNION ALL
            SELECT unnest(consumed_origin_ids) AS marker FROM turns_archive
             WHERE consumed_origin_ids && $2
         )
         SELECT requested.turn_id FROM requested JOIN proven USING (marker)
         UNION
         SELECT turn_id FROM turns WHERE $3 AND turn_id = ANY($1) AND terminal_outcome = 'completed'
         UNION
         SELECT turn_id FROM turns_archive
          WHERE $3 AND turn_id = ANY($1) AND terminal_outcome = 'completed'",
    )
    .bind(turn_ids)
    .bind(markers)
    .bind(include_execution_terminal)
    .fetch_all(pool)
    .await
    .map_err(|e| anyhow!("read turn completion failed: {e}"))
}

pub async fn discord_input_recorded(pool: &PgPool, channel: u64, message: u64) -> Result<bool> {
    discord_input_recorded_except(pool, channel, message, None).await
}

pub async fn discord_input_recorded_except(
    pool: &PgPool,
    channel: u64,
    message: u64,
    provider: Option<&str>,
) -> Result<bool> {
    let found = input_recorded_sql_where(
        "$1::TEXT",
        "($2::TEXT IS NULL OR provider IS DISTINCT FROM $2)",
    );
    let recorded = format!("SELECT {found}");
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(recorded))
        .bind(discord_turn_id(channel, message))
        .bind(provider)
        .fetch_one(pool)
        .await?)
}

pub(crate) fn input_recorded_sql(turn_id: &str) -> String {
    input_recorded_sql_where(turn_id, "TRUE")
}

fn input_recorded_sql_where(turn_id: &str, condition: &str) -> String {
    let recorded = format!(
        "{condition} AND (turn_id = {turn_id}
            OR consumed_origin_ids && ARRAY[{turn_id}, 'dlg:' || {turn_id} || '#delivered']::TEXT[])"
    );
    format!(
        "EXISTS (SELECT 1 FROM turns WHERE {recorded}
         UNION ALL SELECT 1 FROM turns_archive WHERE {recorded})"
    )
}

pub fn discord_turn_id(channel_id: u64, message_id: u64) -> String {
    format!("discord:{channel_id}:{message_id}")
}

pub fn discord_delivery_origin(channel_id: u64, message_id: u64) -> String {
    delivery_origin(&discord_turn_id(channel_id, message_id))
}

pub fn delivery_origin(turn_id: &str) -> String {
    format!("dlg:{turn_id}#delivered")
}

pub fn human_origin(turn_id: &str) -> String {
    format!("dlg:{turn_id}#human")
}

pub fn routine_input_origin(routine: &str, run: &str, one_shot: bool, seq: Option<u64>) -> String {
    if let Some(seq) = seq {
        format!("routine:{routine}:seq:{seq}")
    } else if one_shot {
        format!("routine:{routine}:once")
    } else {
        format!("routine:{routine}:run:{run}")
    }
}

pub fn routine_of_input_origin(origin: &str) -> Option<&str> {
    let named = |id: &str| uuid::Uuid::try_parse(id).is_ok_and(|uuid| uuid.to_string() == id);
    let mut parts = origin.strip_prefix("routine:")?.split(':');
    let routine = parts.next().filter(|id| named(id))?;
    let made = match (parts.next()?, parts.next(), parts.next()) {
        ("once", None, None) => true,
        ("run", Some(run), None) => named(run),
        ("seq", Some(seq), None) => seq.parse::<u64>().is_ok_and(|n| n.to_string() == seq),
        _ => false,
    };
    made.then_some(routine)
}

pub fn recorded_origins(turn_id: &str, inputs: &[String], person_wrote: bool) -> Vec<String> {
    let mut origins = inputs.to_vec();
    origins.extend(person_wrote.then(|| human_origin(turn_id)));
    origins
}

fn u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
