use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::db::normalized_opt;
use crate::db::session_agent_resolution::resolve_agent_id_for_session_pg;
use crate::db::timestamps::parse_timestamp;

#[cfg(all(test, unix))]
#[path = "turns/timestamp_tests.rs"]
mod timestamp_tests;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTokenUsage {
    pub input_tokens: u64,
    pub cache_create_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
}

impl TurnTokenUsage {
    /// Tokens occupying the model context for the final request in the turn.
    ///
    /// Anthropic reports cache reads, cache writes, and uncached input as
    /// separate fields for pricing/rate-limit purposes. For context-window
    /// occupancy, cached prefixes still count as prompt tokens.
    pub fn context_occupancy_input_tokens(self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_create_tokens)
            .saturating_add(self.cache_read_tokens)
    }
}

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
    pub dispatch_id: Option<String>,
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
    let dispatch_id = normalized_opt(entry.dispatch_id.as_deref());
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
        dispatch_id.as_deref(),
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
            dispatch_id,
            started_at,
            finished_at,
            duration_ms,
            input_tokens,
            cache_create_tokens,
            cache_read_tokens,
            output_tokens
         ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8, $9,
            $10, $11,
            $12, $13, $14, $15, $16
         )
         ON CONFLICT(turn_id) DO UPDATE SET
            session_key = COALESCE(EXCLUDED.session_key, turns.session_key),
            thread_id = COALESCE(EXCLUDED.thread_id, turns.thread_id),
            thread_title = COALESCE(EXCLUDED.thread_title, turns.thread_title),
            channel_id = EXCLUDED.channel_id,
            agent_id = COALESCE(EXCLUDED.agent_id, turns.agent_id),
            provider = COALESCE(EXCLUDED.provider, turns.provider),
            session_id = COALESCE(EXCLUDED.session_id, turns.session_id),
            dispatch_id = COALESCE(EXCLUDED.dispatch_id, turns.dispatch_id),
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
    .bind(dispatch_id)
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
    record_turn_receipt_checked(conn, receipt, false, None).await
}

#[cfg(unix)]
pub async fn record_native_turn_receipt(pool: &PgPool, receipt: &TurnReceipt<'_>) -> Result<()> {
    let mut conn = pool.acquire().await?;
    record_turn_receipt_checked(&mut conn, receipt, true, None).await
}

pub(crate) async fn record_turn_receipt_checked(
    conn: &mut sqlx::PgConnection,
    receipt: &TurnReceipt<'_>,
    exact: bool,
    usage: Option<TurnTokenUsage>,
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
            input_tokens, cache_create_tokens, cache_read_tokens, output_tokens
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $7,
                   COALESCE($11::bigint, 0), COALESCE($12::bigint, 0), COALESCE($13::bigint, 0), COALESCE($14::bigint, 0))
         ON CONFLICT(turn_id) DO UPDATE SET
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

/// Writes the origins of an execution a same-id retry continues onto its row without a terminal,
/// so the retry's own receipt settles them. The receipt's outcome is not written here.
pub async fn carry_turn_origins(pool: &PgPool, receipt: &TurnReceipt<'_>) -> Result<()> {
    let started_at = normalized_opt(receipt.started_at)
        .and_then(|value| parse_timestamp(&value).ok())
        .unwrap_or(receipt.confirmed_at);
    sqlx::query(
        "INSERT INTO turns (
            turn_id, session_key, channel_id, agent_id, provider, started_at, finished_at,
            consumed_origin_ids
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT(turn_id) DO UPDATE SET
            consumed_origin_ids = ARRAY(
                SELECT DISTINCT origin
                FROM unnest(turns.consumed_origin_ids || EXCLUDED.consumed_origin_ids) AS origin
                ORDER BY origin
            )",
    )
    .bind(receipt.turn_id.trim())
    .bind(normalized_opt(receipt.session_key))
    .bind(receipt.channel_id.trim())
    .bind(normalized_opt(receipt.agent_id))
    .bind(receipt.provider)
    .bind(started_at)
    .bind(receipt.confirmed_at)
    .bind(receipt.consumed_origin_ids)
    .execute(pool)
    .await
    .map_err(|e| anyhow!("carry turn origins failed: {e}"))?;
    Ok(())
}

/// Whether `turn_id` still has no terminal and carries origins including `origins`.
pub async fn turn_origins_carried(
    pool: &PgPool,
    turn_id: &str,
    origins: &[String],
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM turns WHERE turn_id = $1 AND terminal_outcome IS NULL
                AND cardinality(consumed_origin_ids) > 0 AND consumed_origin_ids @> $2::TEXT[])",
    )
    .bind(turn_id)
    .bind(origins)
    .fetch_one(pool)
    .await
    .map_err(|e| anyhow!("read carried turn origins failed: {e}"))
}

/// A committed terminal receipt naming one origin.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct OriginReceipt {
    pub provider: Option<String>,
    pub turn_id: String,
    pub channel_id: String,
    pub terminal_outcome: String,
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
        "SELECT turn_id, channel_id, provider, terminal_outcome, terminal_confirmed_at FROM (
            SELECT turn_id, channel_id, agent_id, provider, terminal_outcome, terminal_confirmed_at, 0 AS tier
            FROM turns WHERE consumed_origin_ids @> ARRAY[$1]::TEXT[]
            UNION ALL
            SELECT turn_id, channel_id, agent_id, provider, terminal_outcome, terminal_confirmed_at, 1 AS tier
            FROM turns_archive WHERE consumed_origin_ids @> ARRAY[$1]::TEXT[]
         ) found
         WHERE terminal_outcome IS NOT NULL AND (agent_id = NULLIF($2, '') OR channel_id = ANY($3))
           AND (NOT $4 OR ((agent_id IS NULL OR $2 = '' OR agent_id = $2) AND
                           (cardinality($3::text[]) = 0 OR channel_id = ANY($3))))
         ORDER BY terminal_confirmed_at, tier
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
    let key = discord_turn_id(channel, message);
    let delivered = delivery_origin(&key);
    let origins = [key.as_str(), delivered.as_str()];
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM turns WHERE turn_id = $1 OR consumed_origin_ids && $2::TEXT[]
         UNION ALL SELECT 1 FROM turns_archive WHERE turn_id = $1 OR consumed_origin_ids && $2::TEXT[])",
    ).bind(&key).bind(&origins[..]).fetch_one(pool).await?)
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
