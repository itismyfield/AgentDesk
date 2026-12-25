use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::db::normalized_opt;
use crate::db::session_agent_resolution::resolve_agent_id_for_session_pg;
use crate::db::timestamps::parse_timestamp;
pub use crate::domain::token_usage::TurnTokenUsage;

#[cfg(all(test, unix))]
#[path = "turns/timestamp_tests.rs"]
mod timestamp_tests;

#[cfg(test)]
mod tests {
    use super::TurnTokenUsage;

    #[test]
    fn context_occupancy_counts_cached_and_uncached_input_tokens() {
        let no_cache = TurnTokenUsage {
            input_tokens: 850,
            cache_create_tokens: 0,
            cache_read_tokens: 0,
            output_tokens: 42,
        };
        assert_eq!(no_cache.context_occupancy_input_tokens(), 850);

        let cache_read = TurnTokenUsage {
            input_tokens: 50,
            cache_create_tokens: 0,
            cache_read_tokens: 200_000,
            output_tokens: 42,
        };
        assert_eq!(cache_read.context_occupancy_input_tokens(), 200_050);

        let cache_create = TurnTokenUsage {
            input_tokens: 21,
            cache_create_tokens: 188_086,
            cache_read_tokens: 0,
            output_tokens: 393,
        };
        assert_eq!(cache_create.context_occupancy_input_tokens(), 188_107);
    }

    #[test]
    fn context_occupancy_saturates_on_overflow() {
        let usage = TurnTokenUsage {
            input_tokens: u64::MAX,
            cache_create_tokens: 1,
            cache_read_tokens: 1,
            output_tokens: 0,
        };

        assert_eq!(usage.context_occupancy_input_tokens(), u64::MAX);
    }
}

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
    pub duration_ms: Option<i64>,
    pub token_usage: TurnTokenUsage,
}

pub async fn upsert_turn_owned_db(
    pg_pool: Option<&PgPool>,
    entry: &PersistTurnOwned,
) -> Result<()> {
    let pool = pg_pool.ok_or_else(|| anyhow!("postgres pool unavailable for turns upsert"))?;
    upsert_turn_owned_pg(pool, entry).await
}

async fn upsert_turn_owned_pg(pool: &PgPool, entry: &PersistTurnOwned) -> Result<()> {
    let turn_id = entry.turn_id.trim();
    if turn_id.is_empty() {
        return Err(anyhow!("turn_id is required"));
    }

    let channel_id = entry.channel_id.trim();
    if channel_id.is_empty() {
        return Err(anyhow!("channel_id is required"));
    }

    let session_key = normalized_opt(entry.session_key.as_deref());
    let thread_id = normalized_opt(entry.thread_id.as_deref());
    let thread_title = normalized_opt(entry.thread_title.as_deref());
    let provider = normalized_opt(entry.provider.as_deref());
    let session_id = normalized_opt(entry.session_id.as_deref());
    let started_at = normalized_opt(entry.started_at.as_deref())
        .map(|value| parse_timestamp(&value))
        .transpose()?
        .unwrap_or_else(chrono::Utc::now);
    let finished_at = normalized_opt(entry.finished_at.as_deref())
        .map(|value| parse_timestamp(&value))
        .transpose()?
        .unwrap_or_else(chrono::Utc::now);
    let agent_id = resolve_agent_id_for_session_pg(
        pool,
        entry.agent_id.as_deref(),
        session_key.as_deref(),
        None,
        thread_id.as_deref(),
        Some(channel_id),
    )
    .await;

    sqlx::query(
        "INSERT INTO turns (
            turn_id,
            session_key,
            thread_id,
            thread_title,
            channel_id,
            agent_id,
            provider,
            session_id,
            started_at,
            finished_at,
            duration_ms,
            input_tokens,
            cache_create_tokens,
            cache_read_tokens,
            output_tokens
         ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8,
            $9, $10,
            $11, $12, $13, $14, $15
         )
         ON CONFLICT(turn_id) DO UPDATE SET
            session_key = COALESCE(EXCLUDED.session_key, turns.session_key),
            thread_id = COALESCE(EXCLUDED.thread_id, turns.thread_id),
            thread_title = COALESCE(EXCLUDED.thread_title, turns.thread_title),
            channel_id = EXCLUDED.channel_id,
            agent_id = COALESCE(EXCLUDED.agent_id, turns.agent_id),
            provider = COALESCE(EXCLUDED.provider, turns.provider),
            session_id = COALESCE(EXCLUDED.session_id, turns.session_id),
            started_at = COALESCE(EXCLUDED.started_at, turns.started_at),
            finished_at = COALESCE(EXCLUDED.finished_at, turns.finished_at),
            duration_ms = COALESCE(EXCLUDED.duration_ms, turns.duration_ms),
            input_tokens = CASE
                WHEN EXCLUDED.input_tokens > 0 THEN EXCLUDED.input_tokens
                ELSE turns.input_tokens
            END,
            cache_create_tokens = CASE
                WHEN EXCLUDED.cache_create_tokens > 0 THEN EXCLUDED.cache_create_tokens
                ELSE turns.cache_create_tokens
            END,
            cache_read_tokens = CASE
                WHEN EXCLUDED.cache_read_tokens > 0 THEN EXCLUDED.cache_read_tokens
                ELSE turns.cache_read_tokens
            END,
            output_tokens = CASE
                WHEN EXCLUDED.output_tokens > 0 THEN EXCLUDED.output_tokens
                ELSE turns.output_tokens
            END",
    )
    .bind(turn_id)
    .bind(session_key)
    .bind(thread_id)
    .bind(thread_title)
    .bind(channel_id)
    .bind(agent_id)
    .bind(provider)
    .bind(session_id)
    .bind(started_at)
    .bind(finished_at)
    .bind(entry.duration_ms)
    .bind(u64_to_i64(entry.token_usage.input_tokens))
    .bind(u64_to_i64(entry.token_usage.cache_create_tokens))
    .bind(u64_to_i64(entry.token_usage.cache_read_tokens))
    .bind(u64_to_i64(entry.token_usage.output_tokens))
    .execute(pool)
    .await
    .map_err(|e| anyhow!("persist postgres turn failed: {e}"))?;

    Ok(())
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
    /// How an execution actually ended; a hand-off or retry that keeps the execution is not one.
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

/// The receipt an execution leaves on its `turns` row, independent of any answer text.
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

/// Commits the receipt before returning. The first terminal wins and origins accumulate, so a
/// repeated or concurrent write for the same execution changes nothing it already recorded.
pub async fn record_turn_receipt(pool: &PgPool, receipt: &TurnReceipt<'_>) -> Result<()> {
    let mut conn = pool.acquire().await?;
    record_turn_receipt_pg(&mut conn, receipt).await
}

pub(crate) async fn record_turn_receipt_pg(
    conn: &mut sqlx::PgConnection,
    receipt: &TurnReceipt<'_>,
) -> Result<()> {
    record_turn_receipt_checked(conn, receipt, false, None, None).await
}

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
    // A row needs a start instant; an unreadable one falls back to the terminal instant.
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
            consumed_origin_ids = CASE WHEN $10
                AND turns.terminal_outcome <> EXCLUDED.terminal_outcome
                AND EXCLUDED.terminal_outcome <> 'completed'
            THEN turns.consumed_origin_ids ELSE ARRAY(
                SELECT DISTINCT origin
                FROM unnest(turns.consumed_origin_ids || EXCLUDED.consumed_origin_ids) AS origin
                ORDER BY origin
            ) END,
            started_at = CASE WHEN $10 AND turns.terminal_outcome IS NULL
                AND turns.session_key IS NOT DISTINCT FROM EXCLUDED.session_key
                THEN EXCLUDED.started_at ELSE turns.started_at END,
            finished_at = CASE WHEN $10 AND turns.terminal_outcome IS NULL
                THEN EXCLUDED.finished_at ELSE turns.finished_at END,
            input_tokens = CASE WHEN turns.terminal_outcome IS NULL THEN COALESCE($11, turns.input_tokens) ELSE turns.input_tokens END,
            cache_create_tokens = CASE WHEN turns.terminal_outcome IS NULL THEN COALESCE($12, turns.cache_create_tokens) ELSE turns.cache_create_tokens END,
            cache_read_tokens = CASE WHEN turns.terminal_outcome IS NULL THEN COALESCE($13, turns.cache_read_tokens) ELSE turns.cache_read_tokens END,
            output_tokens = CASE WHEN turns.terminal_outcome IS NULL THEN COALESCE($14, turns.output_tokens) ELSE turns.output_tokens END,
            terminal_outcome = COALESCE(turns.terminal_outcome, EXCLUDED.terminal_outcome),
            terminal_confirmed_at =
                COALESCE(turns.terminal_confirmed_at, EXCLUDED.terminal_confirmed_at)
         WHERE NOT $10::boolean OR (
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
                (SELECT duration_ms FROM archived), duration_ms,
                GREATEST(0, EXTRACT(EPOCH FROM finished_at - started_at) * 1000)::BIGINT)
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

/// A committed terminal receipt naming one origin.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct OriginReceipt {
    pub provider: Option<String>,
    pub turn_id: String,
    pub channel_id: String,
    pub terminal_outcome: String,
    pub retained_reason: Option<String>,
    pub terminal_confirmed_at: chrono::DateTime<chrono::Utc>,
}

/// The terminal receipt of the execution that consumed `origin_id` for this agent, whether the
/// row is still in `turns` or retention already moved it to `turns_archive`.
pub async fn find_origin_receipt(
    pool: &PgPool,
    origin_id: &str,
    agent_id: &str,
    channel_ids: &[String],
) -> Result<Option<OriginReceipt>> {
    origin_receipt(pool, origin_id, agent_id, channel_ids, false).await
}

pub async fn find_agent_input_receipt(
    pool: &PgPool,
    origin_id: &str,
    agent_id: &str,
    channel_ids: &[String],
) -> Result<Option<OriginReceipt>> {
    origin_receipt(pool, origin_id, agent_id, channel_ids, true).await
}

async fn origin_receipt(
    pool: &PgPool,
    origin_id: &str,
    agent_id: &str,
    channel_ids: &[String],
    require_matching_scope: bool,
) -> Result<Option<OriginReceipt>> {
    sqlx::query_as(
        "SELECT turn_id, COALESCE(thread_id, channel_id) AS channel_id, provider, terminal_outcome, terminal_confirmed_at, retained_reason FROM (
            SELECT turn_id, channel_id, thread_id, agent_id, provider, terminal_outcome, terminal_confirmed_at, retained_reason, 0 AS tier
            FROM turns WHERE consumed_origin_ids @> ARRAY[$1]::TEXT[]
            UNION ALL
            SELECT turn_id, channel_id, thread_id, agent_id, provider, terminal_outcome, terminal_confirmed_at, retained_reason, 1 AS tier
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
    .map_err(|e| anyhow!("read turn receipt failed: {e}"))
}

/// Whether `turn_id` committed a `completed` terminal, still in `turns` or moved to the archive.
/// A delivered input also counts when it was merged or completed on a later attempt.
pub async fn turn_completed(pool: &PgPool, turn_id: &str) -> Result<bool> {
    Ok(!find_completed_turn_ids(pool, &[turn_id], true)
        .await?
        .is_empty())
}

/// For catch-up, only a receipt carrying proof of Discord delivery can settle an input.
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
    let recorded = format!("SELECT {}", input_recorded_sql("$1::TEXT"));
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(recorded))
        .bind(discord_turn_id(channel, message))
        .fetch_one(pool)
        .await?)
}

pub(crate) fn input_recorded_sql(turn_id: &str) -> String {
    let recorded = format!(
        "turn_id = {turn_id}
            OR consumed_origin_ids && ARRAY[{turn_id}, 'dlg:' || {turn_id} || '#delivered']::TEXT[]"
    );
    format!(
        "EXISTS (SELECT 1 FROM turns WHERE {recorded}
         UNION ALL SELECT 1 FROM turns_archive WHERE {recorded})"
    )
}

pub fn discord_turn_id(channel_id: u64, message_id: u64) -> String {
    format!("discord:{channel_id}:{message_id}")
}

/// The `dlg:` prefix is reserved for server-minted origins at public ingress.
pub fn discord_delivery_origin(channel_id: u64, message_id: u64) -> String {
    delivery_origin(&discord_turn_id(channel_id, message_id))
}

fn delivery_origin(turn_id: &str) -> String {
    format!("dlg:{turn_id}#delivered")
}

fn u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
