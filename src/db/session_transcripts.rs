use anyhow::{Result, anyhow};
use poise::serenity_prelude::MessageId;
use sqlx::{PgPool, Postgres, Transaction};

use crate::db::normalized_opt;
use crate::db::session_agent_resolution::resolve_agent_id_for_session_pg;
use crate::domain::token_usage::TurnTokenUsage;

pub const TRANSCRIPT_RETENTION_DAYS: i32 = 90;

#[path = "session_transcripts/event.rs"]
mod event;
pub use event::{AnswerAbsenceReason, FinalMessage, headless_final_message};
pub use event::{SessionTranscriptEvent, SessionTranscriptEventKind};

mod channel_clear_boundary;
pub(crate) use channel_clear_boundary::record_native_context_boundary_tx;
pub use channel_clear_boundary::{
    PreviousProviderSession, RecentContextBoundary, RecentContextBoundaryKind,
    SESSION_ROTATION_ATTEMPTS, SESSION_ROTATION_PREFIX, fetch_recent_channel_prompt_context,
    record_recent_context_boundary, without_context_restore,
};

#[derive(Debug, Clone)]
pub struct PersistSessionTranscript<'a> {
    pub turn_id: &'a str,
    pub session_key: Option<&'a str>,
    pub channel_id: Option<&'a str>,
    pub agent_id: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub user_message: &'a str,
    pub assistant_message: &'a str,
    pub events: &'a [SessionTranscriptEvent],
    pub duration_ms: Option<i64>,
    pub turn_started_at_millis: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelTranscriptPair {
    pub user_message: String,
    pub assistant_message: String,
}

pub fn discord_message_started_at_millis(message_id: Option<MessageId>) -> Option<i64> {
    message_id.map(|message_id| message_id.created_at().timestamp_millis())
}

async fn begin_channel_clear_boundary_tx(pool: &PgPool) -> Result<Transaction<'_, Postgres>> {
    pool.begin()
        .await
        .map_err(|error| anyhow!("begin channel clear boundary transaction failed: {error}"))
}

fn chronological_channel_pairs_from_desc(
    mut pairs: Vec<ChannelTranscriptPair>,
) -> Vec<ChannelTranscriptPair> {
    pairs.reverse();
    pairs
}

#[derive(Debug, Clone)]
struct PreparedSessionTranscript {
    turn_id: String,
    session_key: Option<String>,
    channel_id: Option<String>,
    agent_id: Option<String>,
    provider: Option<String>,
    user_message: String,
    assistant_message: String,
    events_json: String,
    duration_ms: Option<i64>,
    channel_context: bool,
    record_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelClearFence {
    channel_id: String,
    pub(crate) generation: i64,
}

pub(crate) async fn channel_clear_fence_tx<'a>(
    pool: &'a PgPool,
    channel_id: &str,
) -> Result<(Transaction<'a, Postgres>, ChannelClearFence)> {
    let mut tx = pool.begin().await?;
    lock_channel_transcript_clear_fence(&mut tx, channel_id).await?;
    let generation = sqlx::query_scalar::<_, i64>(
        "SELECT clear_generation FROM channel_session_clear_boundaries WHERE channel_id = $1",
    )
    .bind(channel_id)
    .fetch_optional(&mut *tx)
    .await?;
    Ok((
        tx,
        ChannelClearFence {
            channel_id: channel_id.to_owned(),
            generation: generation.unwrap_or(0),
        },
    ))
}

#[cfg(any(test, feature = "test-support"))]
pub async fn capture_channel_clear_fence_for_test(
    pool: Option<&PgPool>,
    channel_id: &str,
) -> ChannelClearFence {
    capture_channel_clear_fence(pool, channel_id).await
}

#[cfg(any(test, feature = "test-support"))]
async fn capture_channel_clear_fence(pool: Option<&PgPool>, channel_id: &str) -> ChannelClearFence {
    if let Some(pool) = pool {
        if let Ok((tx, fence)) = channel_clear_fence_tx(pool, channel_id).await {
            if tx.commit().await.is_ok() {
                return fence;
            }
        }
    }
    ChannelClearFence {
        channel_id: channel_id.to_owned(),
        generation: -1,
    }
}

pub async fn routine_attempt_owns_turn_pg(
    pool: Option<&PgPool>,
    turn_id: &str,
    channel_id: &str,
) -> bool {
    let Some(pool) = pool else { return false };
    sqlx::query("SELECT 1 FROM routine_runs WHERE turn_id = $1 AND result_json->>'channel_id' = $2 AND (result_json->>'discord_thread_id' = $2 OR result_json->>'discord_thread_id' IS NULL) LIMIT 2")
        .bind(turn_id)
        .bind(channel_id)
        .fetch_all(pool)
        .await
        .is_ok_and(|rows| rows.len() == 1)
}

pub async fn persist_turn_db(
    pg_pool: Option<&PgPool>,
    entry: PersistSessionTranscript<'_>,
) -> Result<bool> {
    persist_turn_db_with_clear_fence(pg_pool, entry, None).await
}

#[cfg(any(test, feature = "test-support"))]
pub async fn persist_turn_db_with_clear_fence_for_test(
    pg_pool: Option<&PgPool>,
    entry: PersistSessionTranscript<'_>,
    fence: Option<ChannelClearFence>,
) -> Result<bool> {
    persist_turn_db_with_clear_fence(pg_pool, entry, fence).await
}

pub(crate) async fn persist_turn_db_with_clear_fence(
    pg_pool: Option<&PgPool>,
    entry: PersistSessionTranscript<'_>,
    fence: Option<ChannelClearFence>,
) -> Result<bool> {
    persist_turn_db_in_context(pg_pool, entry, fence, true).await
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NativeTranscriptRevision {
    turn_id: String,
    channel_id: String,
    row: Option<(i64, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeTranscriptWrite {
    Committed,
    Changed,
}

pub async fn capture_native_transcript_revision(
    pool: &PgPool,
    turn_id: &str,
    channel_id: &str,
) -> Result<NativeTranscriptRevision> {
    let (turn_id, channel_id) = (turn_id.trim(), channel_id.trim());
    if turn_id.is_empty() || channel_id.is_empty() {
        return Err(anyhow!(
            "native transcript revision requires a turn and channel"
        ));
    }
    let observed = sqlx::query_as::<_, (Option<String>, i64, String)>(
        "SELECT channel_id, id, xmin::text FROM session_transcripts WHERE turn_id = $1",
    )
    .bind(turn_id)
    .fetch_optional(pool)
    .await?;
    let row = match observed {
        Some((channel, id, version)) if channel.as_deref() == Some(channel_id) => {
            Some((id, version))
        }
        Some(_) => {
            return Err(anyhow!(
                "native transcript revision has a different channel"
            ));
        }
        None => None,
    };
    Ok(NativeTranscriptRevision {
        turn_id: turn_id.to_owned(),
        channel_id: channel_id.to_owned(),
        row,
    })
}

enum TranscriptWriter<'a> {
    Ordinary(Option<ChannelClearFence>),
    NativeCompletion(&'a NativeTranscriptRevision, &'a [String]),
}

pub async fn persist_native_completion_cas_db(
    pg_pool: Option<&PgPool>,
    entry: PersistSessionTranscript<'_>,
    record_ids: &[String],
    channel_context: bool,
    expected: &NativeTranscriptRevision,
) -> Result<NativeTranscriptWrite> {
    let writer = TranscriptWriter::NativeCompletion(expected, record_ids);
    let committed = persist_transcript(pg_pool, entry, channel_context, writer).await?;
    Ok(if committed {
        NativeTranscriptWrite::Committed
    } else {
        NativeTranscriptWrite::Changed
    })
}

pub async fn persist_ticketless_run_pg(
    pool: &PgPool,
    entry: PersistSessionTranscript<'_>,
    record_id: &str,
    closed_at: chrono::DateTime<chrono::Utc>,
    usage: TurnTokenUsage,
) -> Result<()> {
    let Some(mut prepared) = prepare_persist_entry_pg(pool, &entry).await? else {
        return Ok(());
    };
    prepared.channel_context = false;
    prepared.duration_ms = prepared.duration_ms.map(|ms| ms.min(i32::MAX.into()));
    prepared.record_ids = vec![record_id.to_owned()];
    let mut tx = pool.begin().await?;
    lock_transcript_records(&mut tx, &prepared.record_ids).await?;
    let unstored: bool = sqlx::query_scalar(
        "SELECT $2::timestamptz > NOW() - make_interval(days => $3::int)
             AND (SELECT COUNT(*) FROM session_transcripts WHERE record_ids && $1::text[]) = 0
             AND NOT EXISTS (
                 SELECT 1 FROM session_transcripts
                 WHERE record_ids IS NULL AND created_at >= $2
             )",
    )
    .bind(&prepared.record_ids)
    .bind(closed_at)
    .bind(TRANSCRIPT_RETENTION_DAYS)
    .fetch_one(&mut *tx)
    .await?;
    if unstored && write_turn_pg_on(&mut *tx, &prepared, false).await? {
        sqlx::query("UPDATE session_transcripts SET created_at = $2 WHERE turn_id = $1")
            .bind(&prepared.turn_id)
            .bind(closed_at)
            .execute(&mut *tx)
            .await?;
        record_ticketless_usage(&mut tx, &prepared, closed_at, usage).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn record_ticketless_usage(
    tx: &mut Transaction<'_, Postgres>,
    entry: &PreparedSessionTranscript,
    closed_at: chrono::DateTime<chrono::Utc>,
    usage: TurnTokenUsage,
) -> Result<()> {
    let count = |tokens: u64| i64::try_from(tokens).unwrap_or(i64::MAX);
    sqlx::query(
        "INSERT INTO turns (
            turn_id, session_key, channel_id, agent_id, provider, started_at, finished_at,
            duration_ms, input_tokens, cache_create_tokens, cache_read_tokens, output_tokens
         ) SELECT $1, $2, $3, $4, $5,
                  $6::timestamptz - GREATEST($7::bigint, 0) * INTERVAL '1 millisecond', $6,
                  $7, $8, $9, $10, $11
         WHERE $1 LIKE 'claude-run:%' OR EXISTS (SELECT 1 FROM turns WHERE turn_id = $1)
         ON CONFLICT (turn_id) DO UPDATE SET
            input_tokens = EXCLUDED.input_tokens,
            cache_create_tokens = EXCLUDED.cache_create_tokens,
            cache_read_tokens = EXCLUDED.cache_read_tokens,
            output_tokens = EXCLUDED.output_tokens
         WHERE turns.output_tokens = 0",
    )
    .bind(&entry.turn_id)
    .bind(&entry.session_key)
    .bind(&entry.channel_id)
    .bind(&entry.agent_id)
    .bind(&entry.provider)
    .bind(closed_at)
    .bind(entry.duration_ms)
    .bind(count(usage.input_tokens))
    .bind(count(usage.cache_create_tokens))
    .bind(count(usage.cache_read_tokens))
    .bind(count(usage.output_tokens))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn persist_turn_db_in_context(
    pg_pool: Option<&PgPool>,
    entry: PersistSessionTranscript<'_>,
    fence: Option<ChannelClearFence>,
    channel_context: bool,
) -> Result<bool> {
    let writer = TranscriptWriter::Ordinary(fence);
    persist_transcript(pg_pool, entry, channel_context, writer).await
}

async fn persist_transcript(
    pg_pool: Option<&PgPool>,
    entry: PersistSessionTranscript<'_>,
    channel_context: bool,
    writer: TranscriptWriter<'_>,
) -> Result<bool> {
    let Some(pool) = pg_pool else {
        return Err(anyhow!("postgres pool is required to persist transcript"));
    };

    let (expected, record_ids) = match &writer {
        TranscriptWriter::NativeCompletion(expected, ids) => (Some(*expected), *ids),
        TranscriptWriter::Ordinary(_) => (None, Default::default()),
    };
    let prepared = prepare_persist_entry_pg(pool, &entry).await?;
    let Some(mut prepared) = prepared else {
        if expected.is_some() {
            return Err(anyhow!("native transcript has no durable contents"));
        }
        return Ok(false);
    };
    prepared.channel_context = channel_context;
    prepared.record_ids = record_ids.to_vec();
    if let Some(expected) = expected
        && (expected.turn_id != prepared.turn_id
            || Some(expected.channel_id.as_str()) != prepared.channel_id.as_deref())
    {
        return Err(anyhow!("native transcript revision scope mismatch"));
    }

    if let TranscriptWriter::Ordinary(Some(captured)) = &writer {
        let Some(channel_id) = prepared.channel_id.as_deref() else {
            tracing::warn!(channel_id = %captured.channel_id, reason = "missing_channel", "transcript fence rejected");
            return Ok(false);
        };
        if captured.channel_id != channel_id {
            tracing::warn!(
                channel_id,
                reason = "channel_mismatch",
                "transcript fence rejected"
            );
            return Ok(false);
        }
        let (mut tx, observed) = match channel_clear_fence_tx(pool, channel_id).await {
            Ok(observation) => observation,
            Err(error) => {
                tracing::warn!(channel_id, reason = "observation_failed", error = %error, "transcript fence rejected");
                return Ok(false);
            }
        };
        if captured.generation != observed.generation {
            tracing::warn!(
                channel_id,
                reason = "generation_mismatch",
                "transcript fence rejected"
            );
            return Ok(false);
        }
        persist_turn_pg_on(&mut *tx, &prepared).await?;
        tx.commit().await?;
        return Ok(true);
    }

    let native = matches!(writer, TranscriptWriter::NativeCompletion(..));
    let started = entry
        .turn_started_at_millis
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis);
    let (Some(channel_id), Some(turn_started_at)) = (prepared.channel_id.as_deref(), started)
    else {
        if native {
            return Err(anyhow!(
                "native completion requires a channel and turn start"
            ));
        }
        persist_turn_pg(pool, &prepared).await?;
        return Ok(true);
    };

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(error) if native => return Err(error.into()),
        Err(error) => {
            tracing::warn!(
                channel_id,
                error = %error,
                "transcript clear-fence transaction unavailable; preserving legacy persistence"
            );
            persist_turn_pg(pool, &prepared).await?;
            return Ok(true);
        }
    };
    if let Err(error) = lock_channel_transcript_clear_fence(&mut tx, channel_id).await {
        if native {
            return Err(error);
        }
        tracing::warn!(
            channel_id,
            error = %error,
            "transcript clear-fence lock unavailable; preserving legacy persistence"
        );
        drop(tx);
        persist_turn_pg(pool, &prepared).await?;
        return Ok(true);
    }

    let boundary = if native {
        sqlx::query_as::<_, (Option<chrono::DateTime<chrono::Utc>>, bool)>(
            "SELECT boundary.cleared_at, EXISTS (
                 SELECT 1 FROM session_transcripts AS transcript
                 WHERE transcript.channel_id = boundary.channel_id AND transcript.turn_id = $2
                   AND transcript.id <= boundary.cleared_through_id
             ) FROM channel_session_clear_boundaries AS boundary WHERE boundary.channel_id = $1",
        )
        .bind(channel_id)
        .bind(&prepared.turn_id)
        .fetch_optional(&mut *tx)
        .await
    } else {
        sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
            "SELECT cleared_at FROM channel_session_clear_boundaries WHERE channel_id = $1",
        )
        .bind(channel_id)
        .fetch_optional(&mut *tx)
        .await
        .map(|row| row.map(|time| (time, false)))
    };
    match boundary {
        Ok(Some((Some(cleared_at), covered))) if turn_started_at <= cleared_at => {
            if !native {
                tx.rollback().await.map_err(|error| {
                    anyhow!("rollback pre-clear transcript transaction failed: {error}")
                })?;
                return Ok(false);
            }
            prepared.channel_context &= covered;
        }
        Ok(_) => {}
        Err(error) if native => return Err(error.into()),
        Err(error) => {
            tracing::warn!(
                channel_id,
                error = %error,
                "transcript clear-boundary lookup unavailable; preserving legacy persistence"
            );
            tx.rollback().await.map_err(|rollback_error| {
                anyhow!(
                    "rollback failed after clear-boundary lookup error ({error}): {rollback_error}"
                )
            })?;
            persist_turn_pg(pool, &prepared).await?;
            return Ok(true);
        }
    }

    if !record_ids.is_empty() {
        lock_transcript_records(&mut tx, record_ids).await?;
    }
    let committed = match expected {
        Some(expected) => persist_native_turn_pg_on(&mut tx, &prepared, expected).await?,
        None => {
            persist_turn_pg_on(&mut *tx, &prepared).await?;
            true
        }
    };
    if committed && !record_ids.is_empty() {
        sqlx::query(
            "WITH replaced AS (
                 DELETE FROM session_transcripts
                 WHERE record_ids && $1::text[] AND turn_id LIKE 'claude-run:%'
                 RETURNING turn_id
             ) DELETE FROM turns USING replaced WHERE turns.turn_id = replaced.turn_id",
        )
        .bind(record_ids)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit()
        .await
        .map_err(|error| anyhow!("commit postgres transcript failed: {error}"))?;
    Ok(committed)
}

async fn lock_channel_transcript_clear_fence(
    tx: &mut Transaction<'_, Postgres>,
    channel_id: &str,
) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(4533, hashtext($1))")
        .bind(channel_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| anyhow!("channel transcript clear fence lock failed: {error}"))?;
    Ok(())
}

async fn lock_transcript_records(
    tx: &mut Transaction<'_, Postgres>,
    record_ids: &[String],
) -> Result<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(10376, key) FROM (
             SELECT DISTINCT hashtext(id) AS key FROM unnest($1::text[]) AS id ORDER BY key
         ) AS keys",
    )
    .bind(record_ids)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn persist_turn_pg(pool: &PgPool, entry: &PreparedSessionTranscript) -> Result<()> {
    persist_turn_pg_on(pool, entry).await
}

async fn persist_turn_pg_on<'e, E>(executor: E, entry: &PreparedSessionTranscript) -> Result<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    write_turn_pg_on(executor, entry, true).await?;
    Ok(())
}

async fn persist_native_turn_pg_on(
    tx: &mut Transaction<'_, Postgres>,
    entry: &PreparedSessionTranscript,
    expected: &NativeTranscriptRevision,
) -> Result<bool> {
    match &expected.row {
        None if write_turn_pg_on(&mut **tx, entry, false).await? => return Ok(true),
        None => {}
        Some((id, version)) => {
            let written = bind_transcript(
                "UPDATE session_transcripts SET
                     session_key = $2,
                     channel_id = $3,
                     agent_id = COALESCE(agent_id, $4),
                     provider = $5,
                     user_message = $6,
                     assistant_message = $7,
                     events_json = CAST($8 AS jsonb),
                     duration_ms = COALESCE((SELECT duration_ms FROM turns WHERE turn_id = $1), $9),
                     channel_context = channel_context AND $10,
                     record_ids = COALESCE(NULLIF($11::text[], '{}'), record_ids)
                 WHERE turn_id = $1 AND channel_id = $3 AND id = $12 AND xmin::text = $13",
                entry,
            )
            .bind(id)
            .bind(version)
            .execute(&mut **tx)
            .await?
            .rows_affected();
            if written == 1 {
                return Ok(true);
            }
        }
    }
    let same = sqlx::query_scalar::<_, bool>(
        "SELECT session_key IS NOT DISTINCT FROM $3
             AND provider IS NOT DISTINCT FROM $4
             AND user_message = $5 AND assistant_message = $6 AND events_json = CAST($7 AS jsonb)
             AND (NOT channel_context OR $8)
             AND COALESCE(NULLIF(record_ids, '{}') && NULLIF($9::text[], '{}'), TRUE)
         FROM session_transcripts WHERE turn_id = $1 AND channel_id = $2 FOR UPDATE",
    )
    .bind(&entry.turn_id)
    .bind(&entry.channel_id)
    .bind(&entry.session_key)
    .bind(&entry.provider)
    .bind(&entry.user_message)
    .bind(&entry.assistant_message)
    .bind(&entry.events_json)
    .bind(entry.channel_context)
    .bind(&entry.record_ids)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(same == Some(true))
}

async fn write_turn_pg_on<'e, E>(
    executor: E,
    entry: &PreparedSessionTranscript,
    replace: bool,
) -> Result<bool>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let result = bind_transcript(
        "INSERT INTO session_transcripts (
            turn_id,
            session_key,
            channel_id,
            agent_id,
            provider,
            user_message,
            assistant_message,
            events_json,
            duration_ms,
            channel_context,
            record_ids
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, CAST($8 AS jsonb),
            COALESCE((SELECT duration_ms FROM turns WHERE turn_id = $1), $9), $10, $11::text[])
         ON CONFLICT (turn_id) DO UPDATE SET
            session_key = EXCLUDED.session_key,
            channel_id = EXCLUDED.channel_id,
            agent_id = COALESCE(EXCLUDED.agent_id, session_transcripts.agent_id),
            provider = EXCLUDED.provider,
            user_message = EXCLUDED.user_message,
            assistant_message = EXCLUDED.assistant_message,
            events_json = EXCLUDED.events_json,
            duration_ms = EXCLUDED.duration_ms,
            channel_context = session_transcripts.channel_context AND EXCLUDED.channel_context,
            record_ids = COALESCE(NULLIF(EXCLUDED.record_ids, '{}'), session_transcripts.record_ids)
         WHERE $12",
        entry,
    )
    .bind(replace)
    .execute(executor)
    .await
    .map_err(|e| anyhow!("persist postgres transcript failed: {e}"))?;
    Ok(result.rows_affected() == 1)
}

fn bind_transcript(
    sql: &'static str,
    entry: &PreparedSessionTranscript,
) -> sqlx::query::Query<'static, Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(sql)
        .bind(&entry.turn_id)
        .bind(&entry.session_key)
        .bind(&entry.channel_id)
        .bind(&entry.agent_id)
        .bind(&entry.provider)
        .bind(&entry.user_message)
        .bind(&entry.assistant_message)
        .bind(&entry.events_json)
        .bind(entry.duration_ms)
        .bind(entry.channel_context)
        .bind(&entry.record_ids)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MementoFeedbackTurnStat {
    pub turn_id: String,
    pub stat_date: String,
    pub agent_id: String,
    pub provider: String,
    pub recall_count: i64,
    pub manual_tool_feedback_count: i64,
    pub manual_covered_recall_count: i64,
    pub auto_tool_feedback_count: i64,
    pub covered_recall_count: i64,
}

pub async fn record_memento_feedback_turn_stats(
    pg_pool: Option<&PgPool>,
    stat: &MementoFeedbackTurnStat,
) -> Result<()> {
    let Some(pool) = pg_pool else {
        return Err(anyhow!(
            "postgres pool is required to record memento feedback stats"
        ));
    };
    validate_memento_feedback_turn_stat(stat)?;

    sqlx::query(
        "INSERT INTO memento_feedback_turn_stats (
            turn_id,
            stat_date,
            agent_id,
            provider,
            recall_count,
            manual_tool_feedback_count,
            manual_covered_recall_count,
            auto_tool_feedback_count,
            covered_recall_count
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (turn_id) DO UPDATE SET
            stat_date = EXCLUDED.stat_date,
            agent_id = EXCLUDED.agent_id,
            provider = EXCLUDED.provider,
            recall_count = EXCLUDED.recall_count,
            manual_tool_feedback_count = EXCLUDED.manual_tool_feedback_count,
            manual_covered_recall_count = EXCLUDED.manual_covered_recall_count,
            auto_tool_feedback_count = EXCLUDED.auto_tool_feedback_count,
            covered_recall_count = EXCLUDED.covered_recall_count",
    )
    .bind(&stat.turn_id)
    .bind(&stat.stat_date)
    .bind(&stat.agent_id)
    .bind(&stat.provider)
    .bind(stat.recall_count)
    .bind(stat.manual_tool_feedback_count)
    .bind(stat.manual_covered_recall_count)
    .bind(stat.auto_tool_feedback_count)
    .bind(stat.covered_recall_count)
    .execute(pool)
    .await
    .map_err(|e| anyhow!("record memento feedback turn stats failed: {e}"))?;

    Ok(())
}

fn validate_memento_feedback_turn_stat(stat: &MementoFeedbackTurnStat) -> Result<()> {
    if stat.turn_id.trim().is_empty() {
        return Err(anyhow!("memento feedback stats require non-empty turn_id"));
    }
    if stat.stat_date.trim().is_empty() {
        return Err(anyhow!(
            "memento feedback stats require non-empty stat_date"
        ));
    }
    if stat.agent_id.trim().is_empty() {
        return Err(anyhow!("memento feedback stats require non-empty agent_id"));
    }
    if stat.provider.trim().is_empty() {
        return Err(anyhow!("memento feedback stats require non-empty provider"));
    }

    for (label, value) in [
        ("recall_count", stat.recall_count),
        (
            "manual_tool_feedback_count",
            stat.manual_tool_feedback_count,
        ),
        (
            "manual_covered_recall_count",
            stat.manual_covered_recall_count,
        ),
        ("auto_tool_feedback_count", stat.auto_tool_feedback_count),
        ("covered_recall_count", stat.covered_recall_count),
    ] {
        if value < 0 {
            return Err(anyhow!(
                "memento feedback stats {label} must be non-negative"
            ));
        }
    }
    if stat.manual_covered_recall_count > stat.recall_count {
        return Err(anyhow!(
            "manual_covered_recall_count cannot exceed recall_count"
        ));
    }
    if stat.covered_recall_count > stat.recall_count {
        return Err(anyhow!("covered_recall_count cannot exceed recall_count"));
    }
    Ok(())
}

fn prepare_persist_entry_base(
    entry: &PersistSessionTranscript<'_>,
) -> Result<Option<PreparedSessionTranscript>> {
    let turn_id = entry.turn_id.trim();
    if turn_id.is_empty() {
        return Err(anyhow!("turn_id is required"));
    }

    let user_message = storable(entry.user_message);
    let assistant_message = storable(entry.assistant_message);
    let events = normalize_events(entry.events);
    if user_message.is_empty() && assistant_message.is_empty() && events.is_empty() {
        return Ok(None);
    }

    let events_json = serde_json::to_string(&events)?;

    Ok(Some(PreparedSessionTranscript {
        turn_id: turn_id.to_string(),
        session_key: normalized_opt(entry.session_key),
        channel_id: normalized_opt(entry.channel_id),
        agent_id: None,
        provider: normalized_opt(entry.provider),
        user_message,
        assistant_message,
        events_json,
        duration_ms: entry.duration_ms,
        channel_context: true,
        record_ids: Vec::new(),
    }))
}

async fn prepare_persist_entry_pg(
    pool: &PgPool,
    entry: &PersistSessionTranscript<'_>,
) -> Result<Option<PreparedSessionTranscript>> {
    let Some(mut prepared) = prepare_persist_entry_base(entry)? else {
        return Ok(None);
    };

    prepared.agent_id = resolve_agent_id_for_session_pg(
        pool,
        entry.agent_id,
        prepared.session_key.as_deref(),
        None,
        None,
        None,
    )
    .await;

    Ok(Some(prepared))
}

fn storable(text: &str) -> String {
    text.replace('\0', "").trim().to_string()
}

fn normalize_events(events: &[SessionTranscriptEvent]) -> Vec<SessionTranscriptEvent> {
    events
        .iter()
        .filter_map(|event| {
            let mut normalized = event.clone();
            normalized.content = storable(&normalized.content);
            for field in [
                &mut normalized.summary,
                &mut normalized.tool_name,
                &mut normalized.status,
            ] {
                *field = field.as_deref().map(storable).filter(|v| !v.is_empty());
            }

            if normalized.content.is_empty()
                && normalized.summary.is_none()
                && normalized.tool_name.is_none()
                && !matches!(
                    normalized.kind,
                    SessionTranscriptEventKind::Thinking
                        | SessionTranscriptEventKind::Result
                        | SessionTranscriptEventKind::Error
                        | SessionTranscriptEventKind::System
                )
            {
                return None;
            }

            Some(normalized)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_message_start_millis_uses_serenity_snowflake_timestamp() {
        let message_id = MessageId::new(1);

        assert_eq!(
            discord_message_started_at_millis(Some(message_id)),
            Some(message_id.created_at().timestamp_millis())
        );
        assert_eq!(discord_message_started_at_millis(None), None);
    }

    #[tokio::test]
    async fn late_native_completion_does_not_overwrite_a_same_turn_successor_pg() -> Result<()> {
        use clear_fence_pg_tests::{create_pool, entry};

        let (db, pool) = create_pool().await;
        let (turn_id, channel) = ("discord:9054:1", "9054");
        let events = |content: &str| {
            [SessionTranscriptEvent {
                content: content.to_owned(),
                ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolUse)
            }]
        };
        let old_events = events("old tool");
        let next_events = events("next tool");
        let old = PersistSessionTranscript {
            assistant_message: "old body",
            events: &old_events,
            ..entry(turn_id, channel, 0)
        };
        let next = PersistSessionTranscript {
            assistant_message: "next body",
            events: &next_events,
            ..old.clone()
        };
        let capture = || capture_native_transcript_revision(&pool, turn_id, channel);
        let empty = capture().await?;
        assert_eq!(
            persist_native_completion_cas_db(Some(&pool), old.clone(), &[], true, &empty).await?,
            NativeTranscriptWrite::Committed,
        );
        let version = capture().await?;
        assert_eq!(
            persist_native_completion_cas_db(Some(&pool), next.clone(), &[], true, &version)
                .await?,
            NativeTranscriptWrite::Committed,
        );
        let committed = capture().await?;
        assert_eq!(
            committed.row.as_ref().map(|row| row.0),
            version.row.as_ref().map(|row| row.0)
        );
        assert_ne!(committed, version);

        for stale in [&empty, &version] {
            assert_eq!(
                persist_native_completion_cas_db(Some(&pool), old.clone(), &[], true, stale)
                    .await?,
                NativeTranscriptWrite::Changed,
            );
        }
        assert_eq!(
            persist_native_completion_cas_db(Some(&pool), next, &[], true, &version).await?,
            NativeTranscriptWrite::Committed,
        );
        assert_eq!(capture().await?, committed);
        let (body, events, context): (String, serde_json::Value, bool) = sqlx::query_as(
            "SELECT assistant_message, events_json, channel_context FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(turn_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(body, "next body");
        assert_eq!(events, serde_json::to_value(next_events)?);
        assert!(context);
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_turn_reads_one_duration_from_either_table_in_any_store_order_pg() -> Result<()> {
        use crate::db::turns::{
            TerminalOutcome, TurnReceipt, completed_duration_ms, measure_turn_receipt,
            record_turn_receipt,
        };
        use clear_fence_pg_tests::{create_pool, entry};

        let (db, pool) = create_pool().await;
        let confirmed_at = chrono::DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let started = (confirmed_at - chrono::Duration::seconds(5)).to_rfc3339();
        let duration = completed_duration_ms(&started, confirmed_at);
        let transcript = async |turn: &str, duration_ms: Option<i64>| {
            let expected = capture_native_transcript_revision(&pool, turn, "1").await?;
            let entry = PersistSessionTranscript {
                duration_ms,
                ..entry(turn, "1", 0)
            };
            persist_native_completion_cas_db(Some(&pool), entry, &[], true, &expected).await
        };
        let statistics = async |turn: &str| {
            let receipt = TurnReceipt {
                turn_id: turn,
                channel_id: "1",
                agent_id: None,
                provider: "antigravity",
                session_key: None,
                started_at: Some(&started),
                consumed_origin_ids: &[],
                outcome: TerminalOutcome::Completed,
                confirmed_at,
            };
            record_turn_receipt(&pool, &receipt).await?;
            measure_turn_receipt(&mut *pool.acquire().await?, &receipt).await?;
            anyhow::Ok(())
        };
        transcript("discord:1:1", duration).await?;
        statistics("discord:1:1").await?;
        transcript("discord:1:1", Some(9_000)).await?;
        statistics("discord:1:2").await?;
        transcript("discord:1:2", None).await?;
        transcript("discord:1:3", Some(7_000)).await?;
        let rows: Vec<(String, Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT turn_id, s.duration_ms::BIGINT, t.duration_ms
             FROM session_transcripts s FULL JOIN turns t USING (turn_id) ORDER BY turn_id",
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            rows,
            [
                ("discord:1:1".to_owned(), Some(5_000), Some(5_000)),
                ("discord:1:2".to_owned(), Some(5_000), Some(5_000)),
                ("discord:1:3".to_owned(), Some(7_000), None),
            ]
        );
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn one_record_is_stored_once_in_either_order_pg() -> Result<()> {
        use clear_fence_pg_tests::{create_pool, entry};

        let (db, pool) = create_pool().await;
        let now = chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp(), 0).unwrap();
        let ago = |minutes: i64| now - chrono::Duration::minutes(minutes);
        let usage = TurnTokenUsage::default();
        let run = async |id: &str, minutes: i64| {
            let turn = format!("claude-run:1:{id}");
            persist_ticketless_run_pg(&pool, entry(&turn, "1", 0), id, ago(minutes), usage).await
        };
        let registered = async |turn: &str, channel: &str, ids: &[&str]| {
            let expected = capture_native_transcript_revision(&pool, turn, channel).await?;
            let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
            let entry = entry(turn, channel, 0);
            persist_native_completion_cas_db(Some(&pool), entry, &ids, true, &expected).await
        };
        let (expired, kept) = (91 * 24 * 60, 89 * 24 * 60);
        run("expired", expired).await?;
        run("kept", kept).await?;
        sqlx::query(
            "INSERT INTO session_transcripts (turn_id, channel_id, created_at)
             VALUES ('discord:2:old-build', '2', $1)",
        )
        .bind(ago(20))
        .execute(&pool)
        .await?;
        for (id, minutes) in [("before", 30), ("same", 20), ("notice", 19), ("notice", 19)] {
            run(id, minutes).await?;
        }
        registered("discord:2:unnumbered", "2", &[]).await?;
        registered("discord:2:own", "2", &["own"]).await?;
        run("own", 10).await?;
        run("late", 9).await?;
        registered("discord:1:late", "1", &["late"]).await?;
        run("opened", 8).await?;
        run("joined", 7).await?;
        registered("discord:1:whole", "1", &["opened", "joined"]).await?;
        run("joined", 7).await?;
        let rows: Vec<(String, chrono::DateTime<chrono::Utc>)> =
            sqlx::query_as("SELECT turn_id, created_at FROM session_transcripts ORDER BY id")
                .fetch_all(&pool)
                .await?;
        let turns: Vec<_> = rows.iter().map(|row| row.0.as_str()).collect();
        assert_eq!(
            turns,
            [
                "claude-run:1:kept",
                "discord:2:old-build",
                "claude-run:1:notice",
                "discord:2:unnumbered",
                "discord:2:own",
                "discord:1:late",
                "discord:1:whole",
            ]
        );
        assert_eq!((rows[0].1, rows[2].1), (ago(kept), ago(19)));

        for at in 0..20 {
            let (id, turn) = (format!("race-{at}"), format!("discord:1:race-{at}"));
            let ids = [id.as_str()];
            let (saved, stored) = tokio::join!(run(&id, 1), registered(&turn, "1", &ids));
            saved?;
            assert_eq!(stored?, NativeTranscriptWrite::Committed);
        }
        let raced: Vec<bool> = sqlx::query_scalar(
            "SELECT turn_id LIKE 'discord:%' FROM session_transcripts
             WHERE record_ids[1] LIKE 'race-%'",
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(raced, [true; 20]);
        let counted: Vec<String> =
            sqlx::query_scalar("SELECT turn_id FROM turns ORDER BY finished_at")
                .fetch_all(&pool)
                .await?;
        assert_eq!(counted, ["claude-run:1:kept", "claude-run:1:notice"]);
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_retry_that_names_another_record_deletes_no_answer_pg() -> Result<()> {
        use clear_fence_pg_tests::{create_pool, entry};

        let (db, pool) = create_pool().await;
        let (turn, other) = ("discord:1:own", "claude-run:2:other");
        let closed = chrono::Utc::now();
        persist_ticketless_run_pg(
            &pool,
            entry(other, "2", 0),
            "other",
            closed,
            TurnTokenUsage::default(),
        )
        .await?;
        let expected = capture_native_transcript_revision(&pool, turn, "1").await?;
        let save = async |id: &str| {
            let ids = [id.to_owned()];
            let entry = entry(turn, "1", 0);
            persist_native_completion_cas_db(Some(&pool), entry, &ids, true, &expected).await
        };
        assert_eq!(save("own").await?, NativeTranscriptWrite::Committed);
        assert_eq!(save("own").await?, NativeTranscriptWrite::Committed);
        assert_eq!(save("other").await?, NativeTranscriptWrite::Changed);
        let turns: Vec<String> =
            sqlx::query_scalar("SELECT turn_id FROM session_transcripts ORDER BY id")
                .fetch_all(&pool)
                .await?;
        assert_eq!(turns, [other, turn]);

        sqlx::query("UPDATE session_transcripts SET record_ids = NULL WHERE turn_id = $1")
            .bind(turn)
            .execute(&pool)
            .await?;
        assert_eq!(save("own").await?, NativeTranscriptWrite::Committed);
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn recent_channel_pairs_query_breaks_created_at_ties_by_desc_id() -> Result<()> {
        let (db, pool): (_, sqlx::PgPool) = clear_fence_pg_tests::create_pool().await;
        sqlx::query(
            "INSERT INTO session_transcripts (turn_id, channel_id, user_message, assistant_message)
             VALUES ('first', 'tied', 'first', 'one'), ('second', 'tied', 'second', 'two'),
                    ('third', 'tied', 'third', 'three')",
        )
        .execute(&pool)
        .await?;
        let (pairs, boundary) = fetch_recent_channel_prompt_context(&pool, "tied", 2).await?;
        assert!(boundary.is_none());
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].user_message, "second");
        assert_eq!(pairs[1].user_message, "third");
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn persisted_clear_boundary_filters_preclear_pairs_without_in_memory_flag() -> Result<()>
    {
        use clear_fence_pg_tests::{CLEARED, create_pool, entry};

        let (db, pool): (_, sqlx::PgPool) = create_pool().await;
        let channel = "persisted";
        let before = entry("before", channel, 0);
        assert!(persist_turn_db(Some(&pool), before).await?);
        record_recent_context_boundary(Some(&pool), channel, &CLEARED).await?;
        let (pairs, boundary) = fetch_recent_channel_prompt_context(&pool, channel, 10).await?;
        assert_eq!(
            boundary.map(|b| b.kind),
            Some(RecentContextBoundaryKind::Cleared)
        );
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].user_message, "secret before clear");

        let fence = capture_channel_clear_fence(Some(&pool), channel).await;
        let mut after = entry("after", channel, 0);
        after.user_message = "post-clear";
        assert!(persist_turn_db_with_clear_fence(Some(&pool), after, Some(fence)).await?);
        let (pairs, boundary) = fetch_recent_channel_prompt_context(&pool, channel, 10).await?;
        assert!(boundary.is_none());
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].user_message, "post-clear");
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn goal_fresh_boundary_blocks_prior_pairs_after_restart_through_fetch_pipeline()
    -> Result<()> {
        let (db, pool) = clear_fence_pg_tests::create_pool().await;
        let fresh = RecentContextBoundary {
            kind: RecentContextBoundaryKind::ContextSevered,
            previous_session: None,
        };
        record_recent_context_boundary(Some(&pool), "goal", &fresh).await?;
        let inserted = sqlx::query(
            "INSERT INTO session_transcripts (turn_id, channel_id, user_message, assistant_message, created_at)
             SELECT label, channel_id, label, 'blocked', cleared_at - age
             FROM channel_session_clear_boundaries
             CROSS JOIN (VALUES ('at', INTERVAL '0'), ('before', INTERVAL '1 second')) AS turns(label, age)
             WHERE channel_id = 'goal'",
        )
        .execute(&pool)
        .await?;
        assert_eq!(inserted.rows_affected(), 2);
        pool.close().await;

        let reopened = db.connect_and_migrate().await;
        let (pairs, boundary) = fetch_recent_channel_prompt_context(&reopened, "goal", 10).await?;
        assert!(pairs.is_empty());
        assert_eq!(
            boundary.map(|b| b.kind),
            Some(RecentContextBoundaryKind::ContextSevered)
        );
        reopened.close().await;
        db.drop().await;
        Ok(())
    }

    #[test]
    fn recent_channel_pairs_are_rendered_oldest_first_after_desc_fetch() {
        let pairs = chronological_channel_pairs_from_desc(vec![
            ChannelTranscriptPair {
                user_message: "higher-id-at-tied-time".to_string(),
                assistant_message: "newer".to_string(),
            },
            ChannelTranscriptPair {
                user_message: "lower-id-at-tied-time".to_string(),
                assistant_message: "older".to_string(),
            },
        ]);

        assert_eq!(pairs[0].user_message, "lower-id-at-tied-time");
        assert_eq!(pairs[1].user_message, "higher-id-at-tied-time");
    }
}

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::expect_used)]
pub mod clear_fence_pg_tests {
    use super::*;
    #[cfg(test)]
    use std::sync::Arc;

    pub const CLEARED: RecentContextBoundary = RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session: None,
    };

    pub async fn create_pool() -> (crate::db::dispatch_test_db::DispatchPostgresTestDb, PgPool) {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_transcript_clear_fence_4533",
            "session transcript clear fence",
        )
        .await;
        let pool = db.connect_and_migrate_with_max_connections(4).await;
        (db, pool)
    }

    #[tokio::test]
    async fn sa2_failed_observation_survives_recovery_pg() {
        let (db, pool) = create_pool().await;
        #[derive(Clone)]
        struct LogWriter(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for LogWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("log lock").extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer = LogWriter(logs.clone());
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        let _guard = tracing::subscriber::set_default(subscriber);
        let captured = capture_channel_clear_fence(Some(&pool), "200").await;
        assert!(
            !persist_turn_db_with_clear_fence(
                Some(&pool),
                entry("cross", "201", 0),
                Some(captured.clone())
            )
            .await
            .expect("cross channel")
        );
        assert!(channel_pairs(&pool, "201").await.is_empty());
        let mut missing = entry("missing", "200", 0);
        missing.channel_id = None;
        missing.session_key = None;
        assert!(
            !persist_turn_db_with_clear_fence(Some(&pool), missing, Some(captured.clone()))
                .await
                .expect("missing channel")
        );
        sqlx::query("ALTER TABLE channel_session_clear_boundaries RENAME TO hidden_boundary")
            .execute(&pool)
            .await
            .expect("hide");
        let failed = capture_channel_clear_fence(Some(&pool), "200").await;
        assert!(
            !persist_turn_db_with_clear_fence(
                Some(&pool),
                entry("unobservable", "200", 0),
                Some(captured)
            )
            .await
            .expect("closed")
        );
        assert!(
            persist_turn_db(Some(&pool), entry("legacy", "200", 0))
                .await
                .expect("legacy fail open")
        );
        sqlx::query("ALTER TABLE hidden_boundary RENAME TO channel_session_clear_boundaries")
            .execute(&pool)
            .await
            .expect("restore");
        assert!(
            !persist_turn_db_with_clear_fence(
                Some(&pool),
                entry("recovered", "200", 0),
                Some(failed)
            )
            .await
            .expect("permanent sentinel")
        );
        assert_eq!(channel_pairs(&pool, "200").await.len(), 1);
        let output = String::from_utf8(logs.lock().expect("logs").clone()).expect("utf8");
        for reason in [
            "missing_channel",
            "channel_mismatch",
            "observation_failed",
            "generation_mismatch",
        ] {
            let line = output
                .lines()
                .find(|line| line.contains(reason))
                .expect(reason);
            assert!(
                line.contains("WARN") && line.contains("channel_id="),
                "{line}"
            );
            if reason == "observation_failed" {
                assert!(line.contains("error="), "{line}");
            }
        }
        pool.close().await;
        db.drop().await;
    }

    pub fn entry<'a>(
        turn_id: &'a str,
        channel_id: &'a str,
        turn_started_at_millis: i64,
    ) -> PersistSessionTranscript<'a> {
        PersistSessionTranscript {
            turn_id,
            session_key: Some("clear-fence-session"),
            channel_id: Some(channel_id),
            agent_id: None,
            provider: Some("claude"),
            user_message: "secret before clear",
            assistant_message: "private answer",
            events: &[],
            duration_ms: None,
            turn_started_at_millis: Some(turn_started_at_millis),
        }
    }

    #[cfg(test)]
    fn bridge_owned_entry<'a>(
        turn_id: &'a str,
        channel_id: &'a str,
        user_msg_id: MessageId,
    ) -> PersistSessionTranscript<'a> {
        let mut entry = entry(turn_id, channel_id, 0);
        entry.turn_started_at_millis = discord_message_started_at_millis(Some(user_msg_id));
        entry
    }

    pub async fn channel_pairs(pool: &PgPool, channel_id: &str) -> Vec<ChannelTranscriptPair> {
        fetch_recent_channel_prompt_context(pool, channel_id, 10)
            .await
            .expect("fetch recent pairs") // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
            .0
    }

    #[cfg(test)]
    async fn boundary_markers(pool: &PgPool, channel_id: &str) -> (i64, i64) {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT clear_generation, cleared_through_id
               FROM channel_session_clear_boundaries
              WHERE channel_id = $1",
        )
        .bind(channel_id)
        .fetch_one(pool)
        .await
        .expect("read clear boundary markers") // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pre_clear_turn_committed_after_boundary_is_not_reinjected_pg() {
        let (db, pool) = create_pool().await;
        let channel_id = "4533001";
        let turn_started_at = chrono::Utc::now() - chrono::Duration::minutes(1);
        record_recent_context_boundary(Some(&pool), channel_id, &CLEARED)
            .await
            .expect("record clear boundary"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module

        let stored = persist_turn_db(
            Some(&pool),
            entry("pre-clear", channel_id, turn_started_at.timestamp_millis()),
        )
        .await
        .expect("persist pre-clear transcript"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module

        assert!(
            !stored,
            "pre-clear turn must be rejected after the boundary commits"
        );
        assert!(
            channel_pairs(&pool, channel_id).await.is_empty(),
            "recent-pairs injection must not observe the rejected pre-clear turn"
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bridge_owned_pre_clear_turn_is_blocked_and_post_clear_turn_is_reinjected_pg() {
        let (db, pool) = create_pool().await;
        let channel_id = "4533002";
        let pre_clear_user_msg_id = MessageId::new(1);
        record_recent_context_boundary(Some(&pool), channel_id, &CLEARED)
            .await
            .expect("record clear boundary"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
        let post_clear_user_msg_id = MessageId::new(u64::MAX);

        let pre_clear_stored = persist_turn_db(
            Some(&pool),
            bridge_owned_entry("bridge-pre-clear", channel_id, pre_clear_user_msg_id),
        )
        .await
        .expect("persist bridge-owned pre-clear transcript"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
        let post_clear_stored = persist_turn_db(
            Some(&pool),
            bridge_owned_entry("bridge-post-clear", channel_id, post_clear_user_msg_id),
        )
        .await
        .expect("persist bridge-owned post-clear transcript"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module

        assert!(
            !pre_clear_stored,
            "bridge-owned turns anchored before /clear must be rejected"
        );
        assert!(
            post_clear_stored,
            "bridge-owned turns anchored after /clear must persist normally"
        );
        let pairs = channel_pairs(&pool, channel_id).await;
        assert_eq!(
            pairs.len(),
            1,
            "only the post-clear bridge turn is injectable"
        );
        assert_eq!(pairs[0].user_message, "secret before clear");
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn boundary_lookup_failure_preserves_legacy_persist_pg() {
        let (db, pool) = create_pool().await;
        let channel_id = "4533003";
        sqlx::query(
            "ALTER TABLE channel_session_clear_boundaries RENAME TO channel_session_clear_boundaries_unavailable",
        )
        .execute(&pool)
        .await
        .expect("hide boundary table"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module

        let stored = persist_turn_db(
            Some(&pool),
            entry(
                "lookup-failure",
                channel_id,
                chrono::Utc::now().timestamp_millis(),
            ),
        )
        .await
        .expect("fall back to legacy transcript persistence"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module

        assert!(
            stored,
            "boundary lookup failure must preserve existing behavior"
        );
        let row_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM session_transcripts WHERE channel_id = $1",
        )
        .bind(channel_id)
        .fetch_one(&pool)
        .await
        .expect("count persisted transcript"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
        assert_eq!(row_count, 1);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clear_that_locks_after_an_earlier_begin_still_hides_the_committed_pair_pg() {
        let (db, pool) = create_pool().await;
        let channel_id = "4533004";

        record_recent_context_boundary(Some(&pool), channel_id, &CLEARED)
            .await
            .expect("seed clear boundary"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module

        let mut clear_tx = begin_channel_clear_boundary_tx(&pool)
            .await
            .expect("begin clear boundary transaction"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
        let clear_begin_at = sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>("SELECT NOW()")
            .fetch_one(&mut *clear_tx)
            .await
            .expect("read the clear transaction timestamp"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module

        let stored = persist_turn_db(
            Some(&pool),
            entry(
                "reversed-clear",
                channel_id,
                (clear_begin_at + chrono::Duration::seconds(1)).timestamp_millis(),
            ),
        )
        .await
        .expect("persist a transcript between the two clear phases"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
        assert!(
            stored,
            "the transcript must commit before the clear takes the channel lock"
        );

        retired_boundary_pg_tests::advance_legacy_boundary(clear_tx, channel_id)
            .await
            .expect("finish clear boundary transaction"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module

        let created_after_cleared = sqlx::query_scalar::<_, bool>(
            "SELECT transcript.created_at > clear_boundary.cleared_at
               FROM session_transcripts AS transcript
               JOIN channel_session_clear_boundaries AS clear_boundary
                 ON clear_boundary.channel_id = transcript.channel_id
              WHERE transcript.channel_id = $1",
        )
        .bind(channel_id)
        .fetch_one(&pool)
        .await
        .expect("compare the transcript and boundary timestamps"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
        assert!(
            created_after_cleared,
            "this schedule is only a regression while created_at > cleared_at"
        );
        assert!(
            channel_pairs(&pool, channel_id).await.is_empty(),
            "a clear that locks after the transcript committed must still cover it"
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn boundary_markers_advance_on_every_clear_pg() {
        let (db, pool) = create_pool().await;
        let channel_id = "4533005";
        let mut observed: Vec<(i64, i64)> = Vec::new();

        for round in 0..3 {
            record_recent_context_boundary(Some(&pool), channel_id, &CLEARED)
                .await
                .expect("record clear boundary"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
            observed.push(boundary_markers(&pool, channel_id).await);

            let turn_id = format!("marker-round-{round}");
            let stored = persist_turn_db(
                Some(&pool),
                entry(
                    &turn_id,
                    channel_id,
                    (chrono::Utc::now() + chrono::Duration::minutes(1)).timestamp_millis(),
                ),
            )
            .await
            .expect("persist a transcript between two clears"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module
            assert!(
                stored,
                "each round must add the transcript row that the next clear has to cover"
            );
        }

        let generations: Vec<i64> = observed.iter().map(|(generation, _)| *generation).collect();
        assert_eq!(
            generations,
            vec![1, 2, 3],
            "clear_generation must advance exactly once per boundary write"
        );
        assert_eq!(
            observed[0].1, 0,
            "the first clear has no transcript row to cover"
        );
        assert!(
            observed[1].1 > observed[0].1 && observed[2].1 > observed[1].1,
            "cleared_through_id must advance as transcripts commit between clears, got {observed:?}"
        );
        assert_eq!(channel_pairs(&pool, channel_id).await.len(), 1);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clear_frontier_filters_before_limit_preserving_later_commit_pg() -> Result<()> {
        let (db, pool) = create_pool().await;
        let channel_id = "4533006";
        record_recent_context_boundary(Some(&pool), channel_id, &CLEARED).await?;
        let clear_tx = begin_channel_clear_boundary_tx(&pool).await?;
        let mut writer_b = pool.begin().await?;
        let b_started = sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>("SELECT NOW()")
            .fetch_one(&mut *writer_b)
            .await?;
        let mut a = entry("limit-A", channel_id, b_started.timestamp_millis());
        a.user_message = "A must be excluded";
        assert!(persist_turn_db(Some(&pool), a).await?);
        retired_boundary_pg_tests::advance_legacy_boundary(clear_tx, channel_id).await?;
        let (_, covered_id) = boundary_markers(&pool, channel_id).await;
        assert!(covered_id > 0);
        lock_channel_transcript_clear_fence(&mut writer_b, channel_id).await?;
        let mut b = entry("limit-B", channel_id, b_started.timestamp_millis());
        b.user_message = "B must survive";
        let prepared = prepare_persist_entry_pg(&pool, &b)
            .await?
            .ok_or_else(|| anyhow!("B must prepare"))?;
        persist_turn_pg_on(&mut *writer_b, &prepared).await?;
        writer_b.commit().await?;

        let rows = sqlx::query_as::<_, (i64, chrono::DateTime<chrono::Utc>, bool)>(
            "SELECT t.id, t.created_at, t.created_at > b.cleared_at
             FROM session_transcripts t
             JOIN channel_session_clear_boundaries b ON b.channel_id = t.channel_id
             WHERE t.channel_id = $1 ORDER BY t.created_at DESC, t.id DESC",
        )
        .bind(channel_id)
        .fetch_all(&pool)
        .await?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, covered_id);
        assert!(rows[1].0 > covered_id);
        assert!(rows[0].1 > rows[1].1 && rows[1].2);
        let (recent, pending) = fetch_recent_channel_prompt_context(&pool, channel_id, 1).await?;
        assert!(pending.is_none());
        assert_eq!(
            recent,
            vec![ChannelTranscriptPair {
                user_message: "B must survive".to_string(),
                assistant_message: "private answer".to_string(),
            }]
        );
        pool.close().await;
        db.drop().await;
        Ok(())
    }
}

#[cfg(test)]
#[path = "session_transcripts_retired_boundary_pg_tests.rs"]
mod retired_boundary_pg_tests;
