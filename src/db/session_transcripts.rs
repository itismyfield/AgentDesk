use anyhow::{Result, anyhow};
use poise::serenity_prelude::MessageId;
use sqlx::{PgPool, Postgres, Transaction};

use crate::db::session_agent_resolution::resolve_agent_id_for_session_pg;

#[path = "session_transcripts/event.rs"]
mod event;
pub use event::{NO_REPLY_RESULT_STATUS, SessionTranscriptEvent, SessionTranscriptEventKind};

mod channel_clear_boundary;
pub use channel_clear_boundary::{
    PreviousProviderSession, RecentContextBoundary, RecentContextBoundaryKind,
    fetch_recent_channel_prompt_context, record_recent_context_boundary,
};

#[derive(Debug, Clone)]
pub struct PersistSessionTranscript<'a> {
    pub turn_id: &'a str,
    pub session_key: Option<&'a str>,
    pub channel_id: Option<&'a str>,
    pub agent_id: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub dispatch_id: Option<&'a str>,
    pub user_message: &'a str,
    pub assistant_message: &'a str,
    pub events: &'a [SessionTranscriptEvent],
    pub duration_ms: Option<i64>,
    /// Unix timestamp (milliseconds) used to fence interactive turns against `/clear`.
    /// `None` preserves persistence for callers that do not represent user turns.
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

/// #5707 phase 1 of a boundary write: open the transaction, take no lock yet.
/// The transaction's `NOW()` — the value that becomes `cleared_at` — is already
/// frozen here, which is why it can be earlier than a transcript this clear
/// ends up covering.
pub async fn begin_channel_clear_boundary_tx(pool: &PgPool) -> Result<Transaction<'_, Postgres>> {
    pool.begin()
        .await
        .map_err(|error| anyhow!("begin channel clear boundary transaction failed: {error}"))
}

pub fn chronological_channel_pairs_from_desc(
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
    dispatch_id: Option<String>,
    user_message: String,
    assistant_message: String,
    events_json: String,
    duration_ms: Option<i64>,
    /// False for a turn kept as evidence only, outside its channel's conversation context.
    channel_context: bool,
}

/// Fixed first observation bound to its exact channel; -1 permanently means failure.
/// A fence captured for one channel must never authorize another channel.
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

/// First observation is immutable, including a failed observation.
/// The caller owns the slot; later captures cannot replace its channel or generation.
pub async fn observe_channel_clear_fence_once(
    slot: &tokio::sync::OnceCell<ChannelClearFence>,
    pool: Option<&PgPool>,
    channel_id: &str,
) {
    slot.get_or_init(|| capture_channel_clear_fence(pool, channel_id))
        .await;
}

#[cfg(any(test, feature = "test-support"))]
pub async fn capture_channel_clear_fence_for_test(
    pool: Option<&PgPool>,
    channel_id: &str,
) -> ChannelClearFence {
    capture_channel_clear_fence(pool, channel_id).await
}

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

/// DM / thread-creation fallback may have no thread, but exact channel ownership
/// is always required; accepting NULL does not authorize a different channel.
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

/// Whether routine run `run_id` was claimed as headless; `None` when no such run exists.
pub async fn routine_run_claimed_headless_pg(
    pool: &PgPool,
    run_id: &str,
) -> sqlx::Result<Option<bool>> {
    sqlx::query_scalar(
        "SELECT COALESCE(run_spec ->> 'execution_mode' = 'headless', FALSE)
         FROM routine_runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn persist_dispatch_evidence(
    pool: &PgPool,
    entry: PersistSessionTranscript<'_>,
) -> Result<bool> {
    let Some(row) = prepare_persist_entry_pg(pool, &entry).await? else {
        return Ok(false);
    };
    let mut tx = pool.begin().await?;
    let inserted = sqlx::query(
        "INSERT INTO session_transcripts (turn_id, session_key, channel_id, agent_id, provider,
            dispatch_id, user_message, assistant_message, events_json, channel_context)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'[]'::jsonb,false) ON CONFLICT (turn_id) DO NOTHING",
    )
    .bind(&row.turn_id)
    .bind(&row.session_key)
    .bind(&row.channel_id)
    .bind(&row.agent_id)
    .bind(&row.provider)
    .bind(&row.dispatch_id)
    .bind(&row.user_message)
    .bind(&row.assistant_message)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let confirmed = inserted == 1 || sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM session_transcripts WHERE turn_id = $1 AND channel_id = $2
            AND provider = $3 AND dispatch_id = $4 AND BTRIM(assistant_message) <> '')"
    ).bind(&row.turn_id).bind(&row.channel_id).bind(&row.provider).bind(&row.dispatch_id)
        .fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(confirmed)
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

enum TranscriptWriter {
    Ordinary(Option<ChannelClearFence>),
    NativeCompletion,
    Delegation,
}

pub async fn persist_native_completion_db(
    pg_pool: Option<&PgPool>,
    entry: PersistSessionTranscript<'_>,
    channel_context: bool,
) -> Result<bool> {
    let writer = TranscriptWriter::NativeCompletion;
    persist_transcript(pg_pool, entry, channel_context, writer).await
}

/// `channel_context` false stores the turn as completion evidence that its channel's
/// recent-context and snapshot reads never return; a stored exclusion is never lifted.
pub async fn persist_turn_db_in_context(
    pg_pool: Option<&PgPool>,
    entry: PersistSessionTranscript<'_>,
    fence: Option<ChannelClearFence>,
    channel_context: bool,
) -> Result<bool> {
    let writer = TranscriptWriter::Ordinary(fence);
    persist_transcript(pg_pool, entry, channel_context, writer).await
}

pub async fn persist_delegation_transcript(
    pool: &PgPool,
    entry: PersistSessionTranscript<'_>,
    channel_context: bool,
) -> Result<bool> {
    persist_transcript(
        Some(pool),
        entry,
        channel_context,
        TranscriptWriter::Delegation,
    )
    .await
}

async fn persist_transcript(
    pg_pool: Option<&PgPool>,
    entry: PersistSessionTranscript<'_>,
    channel_context: bool,
    writer: TranscriptWriter,
) -> Result<bool> {
    let Some(pool) = pg_pool else {
        return Err(anyhow!("postgres pool is required to persist transcript"));
    };

    let prepared = prepare_persist_entry_pg(pool, &entry).await?;
    let Some(mut prepared) = prepared else {
        return Ok(false);
    };
    prepared.channel_context = channel_context;

    // Required proof never falls back to the legacy timestamp/fail-open path.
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
        persist_turn_pg_on(&mut *tx, &prepared, true).await?;
        tx.commit().await?;
        return Ok(true);
    }

    let native = matches!(writer, TranscriptWriter::NativeCompletion);
    let delegation = matches!(writer, TranscriptWriter::Delegation);
    let require_fence = native || delegation;
    let started = entry
        .turn_started_at_millis
        .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis);
    let (Some(channel_id), Some(turn_started_at)) = (prepared.channel_id.as_deref(), started)
    else {
        if require_fence {
            return Err(anyhow!(
                "terminal transcript requires a channel and turn start"
            ));
        }
        persist_turn_pg(pool, &prepared).await?;
        return Ok(true);
    };

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(error) if require_fence => return Err(error.into()),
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
        if require_fence {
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
        Err(error) if require_fence => return Err(error.into()),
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

    persist_turn_pg_on(&mut *tx, &prepared, !delegation).await?;
    tx.commit()
        .await
        .map_err(|error| anyhow!("commit postgres transcript failed: {error}"))?;
    Ok(true)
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

async fn persist_turn_pg(pool: &PgPool, entry: &PreparedSessionTranscript) -> Result<()> {
    persist_turn_pg_on(pool, entry, true).await
}

async fn persist_turn_pg_on<'e, E>(
    executor: E,
    entry: &PreparedSessionTranscript,
    replace: bool,
) -> Result<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query(
        "INSERT INTO session_transcripts (
            turn_id,
            session_key,
            channel_id,
            agent_id,
            provider,
            dispatch_id,
            user_message,
            assistant_message,
            events_json,
            duration_ms,
            channel_context
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, CAST($9 AS jsonb), $10, $11)
         ON CONFLICT (turn_id) DO UPDATE SET
            session_key = EXCLUDED.session_key,
            channel_id = EXCLUDED.channel_id,
            agent_id = COALESCE(EXCLUDED.agent_id, session_transcripts.agent_id),
            provider = EXCLUDED.provider,
            dispatch_id = COALESCE(EXCLUDED.dispatch_id, session_transcripts.dispatch_id),
            user_message = EXCLUDED.user_message,
            assistant_message = EXCLUDED.assistant_message,
            events_json = EXCLUDED.events_json,
            duration_ms = EXCLUDED.duration_ms,
            channel_context = session_transcripts.channel_context AND EXCLUDED.channel_context
         WHERE $12::boolean",
    )
    .bind(&entry.turn_id)
    .bind(&entry.session_key)
    .bind(&entry.channel_id)
    .bind(&entry.agent_id)
    .bind(&entry.provider)
    .bind(&entry.dispatch_id)
    .bind(&entry.user_message)
    .bind(&entry.assistant_message)
    .bind(&entry.events_json)
    .bind(entry.duration_ms)
    .bind(entry.channel_context)
    .bind(replace)
    .execute(executor)
    .await
    .map_err(|e| anyhow!("persist postgres transcript failed: {e}"))?;
    Ok(())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AgyDelegationTerminal {
    turn_id: String,
    channel_id: String,
    result_event_index: u32,
    event: SessionTranscriptEvent,
    agent_id: Option<String>,
}

impl AgyDelegationTerminal {
    pub fn capture(entry: &PersistSessionTranscript<'_>) -> Option<Self> {
        if entry.provider != Some("antigravity") {
            return None;
        }
        let channel_id = normalized_opt(entry.channel_id)?;
        let turn_id = normalized_opt(Some(entry.turn_id))?;
        let mut results = entry
            .events
            .iter()
            .filter_map(normalize_event)
            .enumerate()
            .filter(|(_, event)| event.kind == SessionTranscriptEventKind::Result);
        let (index, event) = results.next()?;
        if results.next().is_some() || event.is_error {
            return None;
        }
        Some(Self {
            turn_id,
            channel_id,
            result_event_index: u32::try_from(index).ok()?,
            event,
            agent_id: normalized_opt(entry.agent_id),
        })
    }

    pub fn agent_id(&self) -> Option<&str> {
        self.agent_id.as_deref()
    }
}

pub async fn persist_agy_delegation_receipt(
    pool: &PgPool,
    receipt: &crate::db::turns::TurnReceipt<'_>,
    terminal: &AgyDelegationTerminal,
) -> Result<()> {
    use crate::db::turns::TerminalOutcome;
    if receipt.provider != "antigravity"
        || receipt.turn_id != terminal.turn_id
        || receipt.channel_id != terminal.channel_id
        || receipt.outcome != TerminalOutcome::Completed
        || terminal.event.kind != SessionTranscriptEventKind::Result
        || terminal.event.is_error
    {
        return Err(anyhow!(
            "delegation terminal evidence does not name a completed AGY turn"
        ));
    }
    let mut event = serde_json::to_value(&terminal.event)?;
    event["result_event_index"] = terminal.result_event_index.into();
    let mut tx = pool.begin().await?;
    crate::db::turns::record_turn_receipt_on(&mut *tx, receipt).await?;
    sqlx::query(
        r#"INSERT INTO session_transcripts (
             turn_id, session_key, channel_id, agent_id, provider, user_message, assistant_message,
             events_json, channel_context
         )
         SELECT $1, $2, $3, $4, 'antigravity', '', '', jsonb_build_array($5::jsonb), FALSE
         FROM turns
         WHERE turn_id = $1 AND channel_id = $3 AND provider = 'antigravity'
           AND (agent_id IS NULL OR $4::text IS NULL OR agent_id = $4)
           AND terminal_outcome = 'completed' AND terminal_confirmed_at = $6
         ON CONFLICT (turn_id) DO UPDATE SET events_json = session_transcripts.events_json
           || CASE WHEN EXISTS (
               SELECT 1 FROM jsonb_array_elements(
                   CASE WHEN jsonb_typeof(session_transcripts.events_json) = 'array'
                        THEN session_transcripts.events_json ELSE '[]'::jsonb END
               ) AS prior(event)
               WHERE prior.event->>'kind' = 'result'
           ) THEN '[{"kind":"result","status":"delegation_evidence_conflict","is_error":true}]'::jsonb
             ELSE EXCLUDED.events_json END
         WHERE session_transcripts.channel_id = EXCLUDED.channel_id
           AND session_transcripts.provider = EXCLUDED.provider
           AND (session_transcripts.agent_id IS NULL OR EXCLUDED.agent_id IS NULL
                OR session_transcripts.agent_id = EXCLUDED.agent_id)
           AND jsonb_typeof(session_transcripts.events_json) = 'array'
           AND NOT (session_transcripts.events_json @> '[{"status":"delegation_evidence_conflict"}]'::jsonb)
           AND NOT EXISTS (
               SELECT 1 FROM jsonb_array_elements(
                   CASE WHEN jsonb_typeof(session_transcripts.events_json) = 'array'
                        THEN session_transcripts.events_json ELSE '[]'::jsonb END
               ) WITH ORDINALITY AS prior(event, ordinal)
               WHERE (prior.event - 'result_event_index') = ($5::jsonb - 'result_event_index')
                 AND COALESCE(prior.event->>'result_event_index', (prior.ordinal - 1)::text)
                      = $5::jsonb->>'result_event_index'
           )"#,
    )
    .bind(receipt.turn_id)
    .bind(receipt.session_key)
    .bind(receipt.channel_id)
    .bind(terminal.agent_id())
    .bind(event)
    .bind(receipt.confirmed_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub enum TerminalTranscriptEvidence {
    Uncommitted,
    Unavailable,
    Antigravity(Vec<serde_json::Value>),
}

#[derive(sqlx::FromRow)]
struct TerminalTranscriptRow {
    receipt: bool,
    agrees: bool,
    provider: Option<String>,
    agent_id: Option<String>,
    events: Option<serde_json::Value>,
}

pub async fn load_terminal_transcript_evidence(
    pool: &PgPool,
    receipt: &crate::db::turns::OriginReceipt,
) -> Result<TerminalTranscriptEvidence> {
    let rows = sqlx::query_as::<_, TerminalTranscriptRow>(
        "WITH stored_receipts AS (
             SELECT channel_id, provider, agent_id, terminal_outcome, terminal_confirmed_at
               FROM turns WHERE turn_id = $1 AND terminal_outcome IS NOT NULL
             UNION ALL
             SELECT channel_id, provider, agent_id, terminal_outcome, terminal_confirmed_at
               FROM turns_archive WHERE turn_id = $1 AND terminal_outcome IS NOT NULL
         ), stored_transcripts AS (
             SELECT channel_id, provider, agent_id, events_json
               FROM session_transcripts WHERE turn_id = $1
             UNION ALL
             SELECT channel_id, provider, agent_id, events_json
               FROM session_transcripts_archive WHERE turn_id = $1
         )
         SELECT TRUE AS receipt,
                COALESCE(channel_id = $2 AND terminal_outcome = $3 AND terminal_confirmed_at = $4, FALSE) AS agrees,
                provider, agent_id, NULL::JSONB AS events
           FROM stored_receipts
         UNION ALL
         SELECT FALSE, COALESCE(channel_id = $2, FALSE), provider, agent_id,
                CASE WHEN provider = 'antigravity' THEN events_json END
           FROM stored_transcripts
          LIMIT 9",
    )
    .bind(&receipt.turn_id)
    .bind(&receipt.channel_id)
    .bind(&receipt.terminal_outcome)
    .bind(receipt.terminal_confirmed_at)
    .fetch_all(pool)
    .await?;
    use TerminalTranscriptEvidence::{Antigravity, Unavailable, Uncommitted};
    if rows.len() >= 9 {
        return Ok(Unavailable);
    }
    let mut receipts = rows.iter().filter(|row| row.receipt);
    let Some(first) = receipts.next() else {
        return Ok(Uncommitted);
    };
    let mut agent = first.agent_id.as_deref();
    if first.provider.as_deref() != Some("antigravity") || !first.agrees {
        return Ok(Unavailable);
    }
    let compatible = |row: &TerminalTranscriptRow, agent: Option<&str>| {
        row.agrees
            && row.provider.as_deref() == Some("antigravity")
            && agent
                .zip(row.agent_id.as_deref())
                .is_none_or(|(expected, actual)| expected == actual)
    };
    for row in receipts {
        if !compatible(row, agent) {
            return Ok(Unavailable);
        }
        agent = agent.or(row.agent_id.as_deref());
    }
    let mut events = Vec::new();
    for row in rows.iter().filter(|row| !row.receipt) {
        if !compatible(row, agent) {
            return Ok(Unavailable);
        }
        agent = agent.or(row.agent_id.as_deref());
        let Some(event) = row.events.as_ref() else {
            return Ok(Unavailable);
        };
        events.push(event.clone());
    }
    Ok(Antigravity(events))
}

/// #4307: per-turn memento recall/feedback stats surfaced by the `/api/stats`
/// reader (`load_memento_feedback_counts`). Restores the writer a1492c05 dropped
/// when it removed the SQLite twin without porting the PG path — the
/// `memento_feedback_turn_stats` table has shipped in the PG schema all along
/// (migrations/postgres/0001_initial_schema.sql) but nothing wrote to it.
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

/// Upsert a turn's memento feedback stats keyed by `turn_id`. Returns `Err`
/// when no PG pool is available (the caller gates on `pg_pool.is_some()`).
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

    let user_message = entry.user_message.trim();
    let assistant_message = entry.assistant_message.trim();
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
        dispatch_id: normalized_opt(entry.dispatch_id),
        user_message: user_message.to_string(),
        assistant_message: assistant_message.to_string(),
        events_json,
        duration_ms: entry.duration_ms,
        channel_context: true,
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
        prepared.dispatch_id.as_deref(),
        None,
    )
    .await;

    Ok(Some(prepared))
}

pub fn dispatch_has_assistant_response_db(
    pg_pool: Option<&PgPool>,
    dispatch_id: &str,
) -> Result<bool> {
    let Some(pool) = pg_pool else {
        return Ok(false);
    };

    let dispatch_id = dispatch_id.to_string();
    run_pg_blocking(pool, move |pool| async move {
        dispatch_has_assistant_response_pg(&pool, &dispatch_id).await
    })
}

async fn dispatch_has_assistant_response_pg(pool: &PgPool, dispatch_id: &str) -> Result<bool> {
    sqlx::query_scalar::<_, bool>(
        "SELECT COUNT(*) > 0
         FROM session_transcripts
         WHERE dispatch_id = $1
           AND BTRIM(assistant_message) <> ''",
    )
    .bind(dispatch_id)
    .fetch_one(pool)
    .await
    .map_err(|e| anyhow!("session transcript lookup failed: {e}"))
}

fn run_pg_blocking<T, F>(
    pool: &PgPool,
    future_factory: impl FnOnce(PgPool) -> F + Send + 'static,
) -> Result<T>
where
    F: std::future::Future<Output = Result<T>> + Send + 'static,
    T: Send + 'static,
{
    crate::utils::async_bridge::block_on_pg_result(pool, future_factory, |error| {
        anyhow!("build runtime for postgres transcript query failed: {error}")
    })
}

fn normalize_events(events: &[SessionTranscriptEvent]) -> Vec<SessionTranscriptEvent> {
    events.iter().filter_map(normalize_event).collect()
}

fn normalize_event(event: &SessionTranscriptEvent) -> Option<SessionTranscriptEvent> {
    let mut normalized = event.clone();
    normalized.content = normalized.content.trim().to_string();
    normalized.summary = normalized_opt(normalized.summary.as_deref());
    normalized.tool_name = normalized_opt(normalized.tool_name.as_deref());
    normalized.status = normalized_opt(normalized.status.as_deref());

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
}

fn normalized_opt(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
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
    async fn recent_channel_pairs_query_breaks_created_at_ties_by_desc_id() -> Result<()> {
        let (db, pool) = clear_fence_pg_tests::create_pool().await;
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

        let (db, pool) = create_pool().await;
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

// Test-only PostgreSQL setup and assertions intentionally fail fast.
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
            dispatch_id: None,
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
    /// `(clear_generation, cleared_through_id)` for a channel's boundary row.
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

    /// #5707 (F3): the reversal `created_at > cleared_at` cannot see.
    ///
    /// The clear freezes its `NOW()` first, a transcript commits on another
    /// connection, and only then does the clear take the channel lock. The
    /// first assertion pins that the timestamp axis alone would expose the row;
    /// the second pins that the frontier marker covers it anyway.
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

        // Barrier: a turn that started after the seeded boundary commits while
        // the clear is parked between its two phases.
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

    /// #5707 (F6): both markers move on every boundary write.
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
        // B resumes the production lock + INSERT path only after C commits.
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
