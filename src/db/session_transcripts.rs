use crate::domain::ids::MessageId;
use anyhow::{Result, anyhow};
use sqlx::{PgPool, Postgres, Transaction, postgres::PgQueryResult};

use crate::db::normalized_opt;
use crate::db::session_agent_resolution::{SessionAgentEvidence, resolve_session_agent_pg};
use crate::domain::token_usage::TurnTokenUsage;

pub const TRANSCRIPT_RETENTION_DAYS: i32 = 90;

#[path = "session_transcripts/event.rs"]
mod event;
pub use event::{AnswerAbsenceReason, FinalMessage, headless_final_message};
pub use event::{SessionTranscriptEvent, SessionTranscriptEventKind};

mod channel_clear_boundary;
pub use channel_clear_boundary::{
    ClosedChannelPrompt, PreviousProviderSession, RecentContextBoundary, RecentContextBoundaryKind,
    SESSION_ROTATION_ATTEMPTS, at_clear_request, channel_edit_inputs, clear_request_floor,
    defer_channel_clear, fetch_channel_prompt_since_clear, fetch_recent_channel_prompt_context,
    idle_previous, pending_idle, record_recent_context_boundary, record_terminal_clear,
    take_closed_channel_prompt, without_context_restore,
};
pub(crate) use channel_clear_boundary::{record_idle_boundary, record_native_context_boundary_tx};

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

pub async fn archive_session_transcripts(pool: &PgPool) -> Result<(PgQueryResult, PgQueryResult)> {
    let mut tx = pool.begin().await?;
    let archived = sqlx::query(
        "INSERT INTO session_transcripts_archive
             (id, turn_id, session_key, channel_id, agent_id, provider, dispatch_id,
              user_message, assistant_message, events_json, duration_ms, created_at)
         SELECT id, turn_id, session_key, channel_id, agent_id, provider, dispatch_id,
                user_message, assistant_message, events_json, duration_ms, created_at
         FROM session_transcripts WHERE created_at < NOW() - make_interval(days => $1)
         FOR UPDATE ON CONFLICT (id) DO NOTHING",
    )
    .bind(TRANSCRIPT_RETENTION_DAYS)
    .execute(&mut *tx)
    .await?;
    let deleted = sqlx::query(
        "DELETE FROM session_transcripts b USING session_transcripts_archive a
         WHERE a.id = b.id AND b.created_at < NOW() - make_interval(days => $1)",
    )
    .bind(TRANSCRIPT_RETENTION_DAYS)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((archived, deleted))
}

pub async fn expire_archive(pool: &PgPool) -> Result<PgQueryResult, sqlx::Error> {
    const DAYS: i32 = TRANSCRIPT_RETENTION_DAYS + 90;
    sqlx::query("DELETE FROM session_transcripts_archive WHERE created_at < NOW() - make_interval(days => $1)")
        .bind(DAYS)
        .execute(pool)
        .await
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

pub async fn capture_native_transcript_revision<'e>(
    executor: impl sqlx::PgExecutor<'e>,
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
        "SELECT channel_id, id, xmin::text FROM transcript_records WHERE turn_id = $1",
    )
    .bind(turn_id)
    .fetch_optional(executor)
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

pub async fn persist_native_completion_cas_tx(
    tx: &mut Transaction<'_, Postgres>,
    entry: PersistSessionTranscript<'_>,
    record_ids: &[String],
    channel_context: bool,
    expected: &NativeTranscriptRevision,
) -> Result<NativeTranscriptWrite> {
    let mut prepared = prepare_persist_entry(&entry, normalized_opt(entry.agent_id))?
        .ok_or_else(|| anyhow!("native transcript has no durable contents"))?;
    prepared.channel_context = channel_context;
    prepared.record_ids = record_ids.to_vec();
    if expected.turn_id != prepared.turn_id
        || Some(expected.channel_id.as_str()) != prepared.channel_id.as_deref()
    {
        return Err(anyhow!("native transcript revision scope mismatch"));
    }
    let turn_started_at = entry
        .turn_started_at_millis
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
        .ok_or_else(|| anyhow!("native completion requires a channel and turn start"))?;
    let committed = write_native_completion_tx(tx, prepared, turn_started_at, expected).await?;
    Ok(if committed {
        NativeTranscriptWrite::Committed
    } else {
        NativeTranscriptWrite::Changed
    })
}

pub async fn begin_ticketless_run_pg(
    pool: &PgPool,
    entry: PersistSessionTranscript<'_>,
    record_id: &str,
    closed_at: chrono::DateTime<chrono::Utc>,
    usage: TurnTokenUsage,
) -> Result<Option<Transaction<'static, Postgres>>> {
    let Some(mut prepared) = prepare_persist_entry_pg(pool, &entry).await? else {
        return Ok(None);
    };
    prepared.channel_context = false;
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
    if !unstored {
        return Ok(None);
    }
    write_turn_pg_on(&mut *tx, &prepared, false, None, Some((closed_at, usage))).await?;
    Ok(Some(tx))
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

    let started = entry
        .turn_started_at_millis
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis);
    if let Some(expected) = expected {
        let Some(turn_started_at) = started else {
            return Err(anyhow!(
                "native completion requires a channel and turn start"
            ));
        };
        let mut tx = pool.begin().await?;
        let committed =
            write_native_completion_tx(&mut tx, prepared, turn_started_at, expected).await?;
        tx.commit()
            .await
            .map_err(|error| anyhow!("commit postgres transcript failed: {error}"))?;
        return Ok(committed);
    }
    let (Some(channel_id), Some(turn_started_at)) = (prepared.channel_id.as_deref(), started)
    else {
        persist_turn_pg_on(pool, &prepared).await?;
        return Ok(true);
    };

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(error) => {
            tracing::warn!(
                channel_id,
                error = %error,
                "transcript clear-fence transaction unavailable; preserving legacy persistence"
            );
            persist_turn_pg_on(pool, &prepared).await?;
            return Ok(true);
        }
    };
    if let Err(error) = lock_channel_transcript_clear_fence(&mut tx, channel_id).await {
        tracing::warn!(
            channel_id,
            error = %error,
            "transcript clear-fence lock unavailable; preserving legacy persistence"
        );
        drop(tx);
        persist_turn_pg_on(pool, &prepared).await?;
        return Ok(true);
    }

    let boundary = sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
        "SELECT cleared_at FROM channel_session_clear_boundaries WHERE channel_id = $1",
    )
    .bind(channel_id)
    .fetch_optional(&mut *tx)
    .await;
    match boundary {
        Ok(Some(Some(cleared_at))) if turn_started_at <= cleared_at => {
            tx.rollback().await.map_err(|error| {
                anyhow!("rollback pre-clear transcript transaction failed: {error}")
            })?;
            return Ok(false);
        }
        Ok(_) => {}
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
            persist_turn_pg_on(pool, &prepared).await?;
            return Ok(true);
        }
    }

    persist_turn_pg_on(&mut *tx, &prepared).await?;
    tx.commit()
        .await
        .map_err(|error| anyhow!("commit postgres transcript failed: {error}"))?;
    Ok(true)
}

async fn write_native_completion_tx(
    tx: &mut Transaction<'_, Postgres>,
    mut prepared: PreparedSessionTranscript,
    turn_started_at: chrono::DateTime<chrono::Utc>,
    expected: &NativeTranscriptRevision,
) -> Result<bool> {
    let channel_id = prepared
        .channel_id
        .clone()
        .ok_or_else(|| anyhow!("native completion requires a channel and turn start"))?;
    lock_channel_transcript_clear_fence(tx, &channel_id).await?;
    let boundary = sqlx::query_as::<_, (Option<chrono::DateTime<chrono::Utc>>, bool)>(
        "SELECT boundary.cleared_at, EXISTS (
             SELECT 1 FROM transcript_records AS transcript
             WHERE transcript.channel_id = boundary.channel_id AND transcript.turn_id = $2
               AND transcript.id <= boundary.cleared_through_id
         ) FROM channel_session_clear_boundaries AS boundary WHERE boundary.channel_id = $1",
    )
    .bind(&channel_id)
    .bind(&prepared.turn_id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((Some(cleared_at), covered)) = boundary
        && turn_started_at <= cleared_at
    {
        prepared.channel_context &= covered;
    }
    if !prepared.record_ids.is_empty() {
        lock_transcript_records(tx, &prepared.record_ids).await?;
    }
    let committed = persist_native_turn_pg_on(tx, &prepared, expected).await?;
    if committed && !prepared.record_ids.is_empty() {
        sqlx::query(
            "WITH replaced AS (
                 DELETE FROM session_transcripts
                 WHERE record_ids && $1::text[] AND turn_id LIKE 'claude-run:%'
                 RETURNING turn_id
             ) DELETE FROM turns USING replaced WHERE turns.turn_id = replaced.turn_id",
        )
        .bind(&prepared.record_ids)
        .execute(&mut **tx)
        .await?;
    }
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

async fn persist_turn_pg_on<'e, E>(executor: E, entry: &PreparedSessionTranscript) -> Result<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    write_turn_pg_on(executor, entry, true, None, None).await?;
    Ok(())
}

async fn persist_native_turn_pg_on(
    tx: &mut Transaction<'_, Postgres>,
    entry: &PreparedSessionTranscript,
    expected: &NativeTranscriptRevision,
) -> Result<bool> {
    if write_turn_pg_on(&mut **tx, entry, false, expected.row.as_ref(), None).await? {
        return Ok(true);
    }
    let same = sqlx::query_scalar::<_, bool>(
        "SELECT st.session_key IS NOT DISTINCT FROM $3
             AND st.provider IS NOT DISTINCT FROM $4
             AND st.user_message = $5 AND st.assistant_message = $6 AND st.events_json = CAST($7 AS jsonb)
             AND (NOT st.channel_context OR $8)
             AND COALESCE(NULLIF(st.record_ids, '{}') && NULLIF($9::text[], '{}'), TRUE)
         FROM transcript_records st JOIN session_transcripts b USING (turn_id) WHERE turn_id = $1 AND st.channel_id = $2 FOR UPDATE OF b",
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
    expected: Option<&(i64, String)>,
    ticketless: Option<(chrono::DateTime<chrono::Utc>, TurnTokenUsage)>,
) -> Result<bool>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let (closed, usage) = ticketless.unzip();
    let usage = usage.unwrap_or_default();
    let count = |tokens: u64| i64::try_from(tokens).unwrap_or(i64::MAX);
    Ok(sqlx::query_scalar(
        "WITH stored AS (
            INSERT INTO session_transcripts AS b
                (turn_id, user_message, assistant_message, events_json, channel_context, record_ids, created_at)
            SELECT $1, $2, $3, $4::jsonb, $5, $6::text[], COALESCE($7, now())
            WHERE $8::bigint IS NULL OR EXISTS (
                SELECT FROM transcript_records st JOIN session_transcripts prior USING (turn_id)
                WHERE prior.id = $8 AND turn_id = $1 AND st.channel_id = $9 FOR UPDATE OF prior)
            ON CONFLICT (turn_id) DO UPDATE SET
                user_message = EXCLUDED.user_message, assistant_message = EXCLUDED.assistant_message,
                events_json = EXCLUDED.events_json, channel_context = b.channel_context AND EXCLUDED.channel_context,
                record_ids = COALESCE(NULLIF(EXCLUDED.record_ids, '{}'), b.record_ids)
            WHERE $10 OR (b.id = $8 AND b.xmin::text = $11)
            RETURNING turn_id
         ), context AS (
            INSERT INTO turns AS t
                (turn_id, channel_id, session_key, agent_id, provider, duration_ms, started_at, finished_at,
                 input_tokens, cache_create_tokens, cache_read_tokens, output_tokens)
            SELECT turn_id, $9, $12, $13, $14, $15,
                   CASE WHEN turn_id LIKE 'claude-run:%' THEN
                       $7::timestamptz - GREATEST($15::bigint, 0) * INTERVAL '1 millisecond' END,
                   CASE WHEN turn_id LIKE 'claude-run:%' THEN $7 END, $16, $17, $18, $19
            FROM stored WHERE NOT EXISTS (SELECT FROM turns_archive a WHERE a.turn_id = stored.turn_id)
            ON CONFLICT (turn_id) DO UPDATE SET
                channel_id = CASE WHEN t.started_at IS NULL THEN EXCLUDED.channel_id ELSE t.channel_id END,
                session_key = COALESCE(t.session_key, EXCLUDED.session_key),
                provider = COALESCE(t.provider, EXCLUDED.provider),
                agent_id = COALESCE(t.agent_id, EXCLUDED.agent_id),
                duration_ms = CASE WHEN t.started_at IS NULL THEN COALESCE(EXCLUDED.duration_ms, t.duration_ms) ELSE COALESCE(t.duration_ms, EXCLUDED.duration_ms) END,
                input_tokens = CASE WHEN $7 IS NOT NULL AND t.output_tokens = 0 THEN $16 ELSE t.input_tokens END,
                cache_create_tokens = CASE WHEN $7 IS NOT NULL AND t.output_tokens = 0 THEN $17 ELSE t.cache_create_tokens END,
                cache_read_tokens = CASE WHEN $7 IS NOT NULL AND t.output_tokens = 0 THEN $18 ELSE t.cache_read_tokens END,
                output_tokens = CASE WHEN $7 IS NOT NULL AND t.output_tokens = 0 THEN $19 ELSE t.output_tokens END
         ), archived AS (
            UPDATE turns_archive a SET agent_id = COALESCE(a.agent_id, $13),
                session_key = COALESCE(a.session_key, $12), provider = COALESCE(a.provider, $14),
                duration_ms = COALESCE(a.duration_ms, $15)
            FROM stored WHERE a.turn_id = stored.turn_id
         ) SELECT EXISTS (SELECT FROM stored)",
    )
    .bind(&entry.turn_id)
    .bind(&entry.user_message)
    .bind(&entry.assistant_message)
    .bind(&entry.events_json)
    .bind(entry.channel_context)
    .bind(&entry.record_ids)
    .bind(closed)
    .bind(expected.map(|row| row.0))
    .bind(&entry.channel_id)
    .bind(replace)
    .bind(expected.map(|row| &row.1))
    .bind(&entry.session_key)
    .bind(&entry.agent_id)
    .bind(&entry.provider)
    .bind(entry.duration_ms)
    .bind(count(usage.input_tokens))
    .bind(count(usage.cache_create_tokens))
    .bind(count(usage.cache_read_tokens))
    .bind(count(usage.output_tokens))
    .fetch_one(executor)
    .await?)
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

fn prepare_persist_entry(
    entry: &PersistSessionTranscript<'_>,
    agent_id: Option<String>,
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
        agent_id,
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
    let Some(mut prepared) = prepare_persist_entry(entry, None)? else {
        return Ok(None);
    };
    let evidence = SessionAgentEvidence {
        explicit_agent_id: entry.agent_id,
        session_key: prepared.session_key.as_deref(),
        ..Default::default()
    };
    prepared.agent_id = resolve_session_agent_pg(pool, evidence).await;
    Ok(Some(prepared))
}

fn storable(text: &str) -> String {
    text.replace('\0', "").trim().to_string()
}

fn normalize_events(events: &[SessionTranscriptEvent]) -> Vec<SessionTranscriptEvent> {
    let mut output = Vec::with_capacity(events.len());
    for event in events {
        let mut normalized = event.clone();
        normalized.content = storable(&normalized.content);
        for field in [
            &mut normalized.summary,
            &mut normalized.tool_name,
            &mut normalized.status,
        ] {
            *field = field.as_deref().map(storable).filter(|v| !v.is_empty());
        }
        SessionTranscriptEvent::append(&mut output, normalized);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    mod moved_parent {
        use super::*;
        use clear_fence_pg_tests::{CLEARED, entry, handover_pool, move_to_22};

        async fn save_pair(pool: &PgPool, channel: &str, turn: &str, agent: &str) -> Result<()> {
            let mut row = entry(turn, channel, 0);
            row.turn_started_at_millis = None;
            row.agent_id = Some(agent);
            row.session_key = None;
            row.user_message = turn;
            assert!(persist_turn_db(Some(pool), row).await?);
            Ok(())
        }

        async fn moved(pool: &PgPool) -> Result<Option<ClosedChannelPrompt>> {
            take_closed_channel_prompt(pool, "reader", "22", &["22".into(), "33".into()], 3).await
        }

        #[tokio::test]
        async fn resumed_parent_quotes_three_recent_pairs_from_closed_channel() -> Result<()> {
            let (db, pool) = handover_pool().await;
            for turn in ["before", "a", "b", "c"] {
                save_pair(&pool, "11", turn, "reader").await?;
            }
            save_pair(&pool, "33", "still-bound", "reader").await?;
            save_pair(&pool, "11", "other-agent", "other").await?;
            save_pair(&pool, "44", "outside-roster", "reader").await?;
            save_pair(&pool, "22", "discord:22:9100000000000000001", "reader").await?;
            assert!(moved(&pool).await?.is_none());
            move_to_22(&pool).await?;
            save_pair(&pool, "11", "late", "reader").await?;
            let old = moved(&pool)
                .await?
                .ok_or_else(|| anyhow!("closed channel"))?;
            assert_eq!(old.channel_id, "11");
            assert_eq!(old.lookup_turn, "before");
            assert_eq!(
                old.pairs
                    .iter()
                    .map(|p| p.user_message.as_str())
                    .collect::<Vec<_>>(),
                ["a", "b", "c"]
            );
            pool.close().await;
            db.drop().await;
            Ok(())
        }

        #[tokio::test]
        async fn first_routine_takes_the_quote_before_the_next_person() -> Result<()> {
            let (db, pool) = handover_pool().await;
            save_pair(&pool, "11", "a", "reader").await?;
            move_to_22(&pool).await?;
            assert!(moved(&pool).await?.is_some());
            save_pair(&pool, "22", "discord:22:9100000000000000001", "reader").await?;
            assert!(moved(&pool).await?.is_none());
            pool.close().await;
            db.drop().await;
            Ok(())
        }

        #[tokio::test]
        async fn newer_destination_skips_closed_channel_context() -> Result<()> {
            let (db, pool) = handover_pool().await;
            save_pair(&pool, "11", "a", "reader").await?;
            move_to_22(&pool).await?;
            save_pair(&pool, "22", "api-request", "reader").await?;
            assert!(moved(&pool).await?.is_none());
            pool.close().await;
            db.drop().await;
            Ok(())
        }

        #[tokio::test]
        async fn concurrent_starts_and_restart_after_stop_take_only_one_quote() -> Result<()> {
            let (db, pool) = handover_pool().await;
            save_pair(&pool, "11", "a", "reader").await?;
            move_to_22(&pool).await?;
            let (first, second) = tokio::try_join!(moved(&pool), moved(&pool))?;
            assert_ne!(first.is_some(), second.is_some());
            pool.close().await;
            let pool = db.connect_and_migrate().await;
            assert!(moved(&pool).await?.is_none());
            pool.close().await;
            db.drop().await;
            Ok(())
        }

        #[tokio::test]
        async fn neither_channel_can_restore_before_clear() -> Result<()> {
            for cleared in ["11", "22"] {
                let (db, pool) = handover_pool().await;
                save_pair(&pool, "11", "before", "reader").await?;
                record_recent_context_boundary(Some(&pool), cleared, &CLEARED).await?;
                save_pair(&pool, "11", "after", "reader").await?;
                move_to_22(&pool).await?;
                let old = moved(&pool).await?.ok_or_else(|| anyhow!("post-clear"))?;
                assert_eq!(old.lookup_turn, "after");
                assert_eq!(old.pairs.len(), 1);
                pool.close().await;
                db.drop().await;
            }
            Ok(())
        }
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
    async fn part_of_a_word_finds_every_known_agents_turn_newest_first_pg() -> Result<()> {
        use crate::services::transcript_view::{
            TranscriptSearch, search_transcripts_pg, transcript_search_deadline,
        };
        use clear_fence_pg_tests::{create_pool, entry};

        let (db, pool) = create_pool().await;
        sqlx::query("INSERT INTO agents (id, name) VALUES ('ada', 'Ada'), ('bob', 'Bob')")
            .execute(&pool)
            .await?;
        for (turn, agent, answer) in [
            ("older", Some("ada"), "내일 세 시로 예약했어요"),
            ("other-word", Some("ada"), "내일 약속했어요"),
            ("newer", Some("bob"), "회의실도 예약했어요"),
            ("ownerless", None, "누군가 예약했어요"),
        ] {
            let mut row = entry(turn, "41", 0);
            row.turn_started_at_millis = None;
            row.session_key = None;
            row.agent_id = agent;
            row.user_message = "부탁해";
            row.assistant_message = answer;
            assert!(persist_turn_db(Some(&pool), row).await?);
        }
        let search = || {
            search_transcripts_pg(
                &pool,
                TranscriptSearch {
                    q: "예약",
                    agent_id: None,
                    from: None,
                    until: None,
                    before: None,
                    limit: 10,
                    deadline: transcript_search_deadline(),
                },
                None,
            )
        };
        let page = search().await?;
        let found: Vec<_> = page
            .results
            .iter()
            .map(|hit| (hit.agent_id.as_str(), hit.turn_id.as_str()))
            .collect();
        assert_eq!(found, [("bob", "newer"), ("ada", "older")]);
        assert!(page.results[0].sentence.contains("예약했어요"));
        assert_eq!(page.next_before, None);

        let mut blocker = pool.begin().await?;
        sqlx::query("LOCK TABLE session_transcripts IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *blocker)
            .await?;
        let stopped = search().await?;
        assert!(stopped.results.is_empty());
        assert!(stopped.next_before.is_some());
        blocker.rollback().await?;

        sqlx::raw_sql(
            "UPDATE session_transcripts SET created_at = NOW() - INTERVAL '3 hours'
              WHERE turn_id = 'older';
             ALTER VIEW transcript_records RENAME TO quick_records;
             CREATE VIEW transcript_records AS SELECT * FROM quick_records
              WHERE created_at > NOW() - INTERVAL '2 hours' OR pg_sleep(5)::text = ''",
        )
        .execute(&pool)
        .await?;
        let narrowed = search().await?;
        assert_eq!(narrowed.results.len(), 1);
        assert_eq!(narrowed.results[0].turn_id, "newer");
        assert!(narrowed.next_before.is_some());
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_partial_transcript_shows_the_receipt_owner_in_either_order_pg() -> Result<()> {
        use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
        use crate::services::transcript_view::{TranscriptListOptions, list_transcripts_page_pg};
        use clear_fence_pg_tests::{create_pool, entry};

        let (db, pool) = create_pool().await;
        sqlx::query("INSERT INTO agents (id, name) VALUES ('reader', 'Reader')")
            .execute(&pool)
            .await?;
        for turn_id in ["receipt-first", "transcript-first"] {
            let save = || {
                persist_turn_db(
                    Some(&pool),
                    PersistSessionTranscript {
                        session_key: None,
                        provider: None,
                        ..entry(turn_id, "1", 0)
                    },
                )
            };
            if turn_id == "transcript-first" {
                assert!(save().await?);
            }
            record_turn_receipt(
                &pool,
                &TurnReceipt {
                    turn_id,
                    channel_id: "1",
                    agent_id: Some("reader"),
                    provider: "codex",
                    session_key: Some("owner"),
                    started_at: None,
                    consumed_origin_ids: &[],
                    outcome: TerminalOutcome::Completed,
                    confirmed_at: chrono::Utc::now(),
                },
            )
            .await?;
            if turn_id == "receipt-first" {
                assert!(save().await?);
            }
        }
        let rows = list_transcripts_page_pg(&pool, "reader", TranscriptListOptions::full(10, None))
            .await?
            .transcripts;
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row.session_key.as_deref(), Some("owner"));
            assert_eq!(row.provider.as_deref(), Some("codex"));
            assert_eq!(row.agent_id.as_deref(), Some("reader"));
        }
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn previous_writer_and_new_writer_share_transcripts_during_upgrade_pg() -> Result<()> {
        use crate::services::transcript_view::{TranscriptListOptions, list_transcripts_page_pg};
        use clear_fence_pg_tests::{channel_pairs, create_pool, entry};

        let (db, pool) = create_pool().await;
        let previous = async |turn: &str, agent: Option<&str>, answer: &str| {
            sqlx::query(
                "INSERT INTO session_transcripts (
                     turn_id, session_key, channel_id, agent_id, provider, user_message,
                     assistant_message, events_json, duration_ms, channel_context, record_ids
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, CAST($8 AS jsonb), $9, $10, $11::text[])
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
            )
            .bind(turn)
            .bind("session")
            .bind("7")
            .bind(agent)
            .bind("claude")
            .bind("question")
            .bind(answer)
            .bind("[]")
            .bind(7000_i64)
            .bind(true)
            .bind(Vec::<String>::new())
            .bind(true)
            .execute(&pool)
            .await
        };
        previous("manual-discord:7:1", Some("reader"), "first").await?;
        previous("manual-discord:7:1", Some("reader"), "corrected").await?;
        let pairs = channel_pairs(&pool, "7").await;
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].assistant_message, "corrected");
        let next = entry("discord:7:2", "7", 0);
        assert!(persist_turn_db(Some(&pool), next.clone()).await?);
        let seen: String = sqlx::query_scalar(
            "SELECT assistant_message FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(next.turn_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(seen, next.assistant_message);
        assert_eq!(channel_pairs(&pool, "7").await.len(), 2);
        sqlx::query("INSERT INTO agents (id, name) VALUES ('assigned', 'Assigned')")
            .execute(&pool)
            .await?;
        let turn = "manual-discord:7:3";
        previous(turn, None, "partial").await?;
        let mut updated = entry(turn, "7", 0);
        updated.agent_id = Some("assigned");
        updated.session_key = Some("session");
        assert!(persist_turn_db(Some(&pool), updated).await?);
        let rows =
            list_transcripts_page_pg(&pool, "assigned", TranscriptListOptions::full(10, None))
                .await?
                .transcripts;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].turn_id, turn);
        assert_eq!(rows[0].agent_id.as_deref(), Some("assigned"));
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_transcript_reads_the_confirmed_turn_duration_in_any_store_order_pg() -> Result<()> {
        use crate::db::turns::{
            TerminalOutcome, TurnReceipt, measure_turn_receipt, record_turn_receipt,
        };
        use crate::services::transcript_view::{TranscriptListOptions, list_transcripts_page_pg};
        use clear_fence_pg_tests::{create_pool, entry};

        let (db, pool) = create_pool().await;
        sqlx::query("INSERT INTO agents (id, name) VALUES ('reader', 'Reader')")
            .execute(&pool)
            .await?;
        let confirmed_at = chrono::DateTime::from_timestamp(1_790_000_000, 600_000).unwrap();
        let started = "2026-09-21T14:13:15Z".to_owned();
        let transcript = async |turn: &str, duration_ms: Option<i64>| {
            let expected = capture_native_transcript_revision(&pool, turn, "1").await?;
            let entry = PersistSessionTranscript {
                duration_ms,
                agent_id: Some("reader"),
                ..entry(turn, "1", 0)
            };
            persist_native_completion_cas_db(Some(&pool), entry, &[], true, &expected).await
        };
        let statistics = async |turn: &str, measure: bool| {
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
            if measure {
                measure_turn_receipt(&mut *pool.acquire().await?, &receipt).await?;
            }
            anyhow::Ok(())
        };
        let read = async |turn: &str| -> Result<Option<i64>> {
            let listed =
                list_transcripts_page_pg(&pool, "reader", TranscriptListOptions::full(10, None))
                    .await?
                    .transcripts;
            let mut listed = listed.into_iter().filter(|view| view.turn_id == turn);
            Ok(listed.next().and_then(|view| view.duration_ms))
        };
        transcript("discord:1:1", None).await?;
        statistics("discord:1:1", true).await?;
        assert_eq!(read("discord:1:1").await?, Some(5_000));
        transcript("discord:1:1", Some(9_000)).await?;
        assert_eq!(read("discord:1:1").await?, Some(5_000));
        statistics("discord:1:2", true).await?;
        transcript("discord:1:2", None).await?;
        assert_eq!(read("discord:1:2").await?, Some(5_000));
        transcript("discord:1:3", Some(7_000)).await?;
        assert_eq!(read("discord:1:3").await?, Some(7_000));
        statistics("discord:1:3", false).await?;
        assert_eq!(read("discord:1:3").await?, Some(7_000));
        statistics("discord:1:3", true).await?;
        assert_eq!(read("discord:1:3").await?, Some(5_000));
        statistics("discord:1:4", false).await?;
        transcript("discord:1:4", Some(7_000)).await?;
        assert_eq!(read("discord:1:4").await?, Some(7_000));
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
        let run = async |id: &str, minutes: i64| -> Result<()> {
            let turn = format!("claude-run:1:{id}");
            if let Some(tx) =
                begin_ticketless_run_pg(&pool, entry(&turn, "1", 0), id, ago(minutes), usage)
                    .await?
            {
                tx.commit().await?;
            }
            Ok(())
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
        let counted: Vec<String> = sqlx::query_scalar(
            "SELECT turn_id FROM turns WHERE finished_at IS NOT NULL ORDER BY finished_at",
        )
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
        begin_ticketless_run_pg(
            &pool,
            entry(other, "2", 0),
            "other",
            closed,
            TurnTokenUsage::default(),
        )
        .await?
        .expect("new transcript")
        .commit()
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

    pub async fn handover_pool() -> (crate::db::dispatch_test_db::DispatchPostgresTestDb, PgPool) {
        let (db, pool) = create_pool().await;
        for (agent, channel) in [("reader", "11"), ("other", "33")] {
            crate::db::agents::insert_agent_channels_for_tests(&pool, agent, Some(channel), None)
                .await;
        }
        (db, pool)
    }

    pub async fn move_to_22(pool: &PgPool) -> Result<()> {
        sqlx::raw_sql(
            "UPDATE agents SET discord_channel_id = '22' WHERE id = 'reader';
             INSERT INTO kv_meta (setting_name, scope_key, value)
             VALUES ('i12551_handover', '22:reader',
                     jsonb_build_object('moved_at', statement_timestamp(), 'sources', ARRAY['11','33'])::text)",
        )
        .execute(pool)
        .await?;
        Ok(())
    }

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
               FROM transcript_records AS transcript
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
             FROM transcript_records t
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
