use std::path::PathBuf;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{PgPool, Postgres, Transaction};

use super::{
    ChannelTranscriptPair, chronological_channel_pairs_from_desc,
    lock_channel_transcript_clear_fence,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecentContextBoundaryKind {
    Cleared,
    ContextSevered,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviousProviderSession {
    pub provider: String,
    pub session_id: String,
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentContextBoundary {
    pub kind: RecentContextBoundaryKind,
    pub previous_session: Option<PreviousProviderSession>,
}

pub async fn record_recent_context_boundary(
    pool: Option<&PgPool>,
    channel_id: &str,
    context: &RecentContextBoundary,
) -> Result<()> {
    record_boundary(pool, channel_id, Some(context)).await
}

#[cfg(any(test, feature = "test-support"))]
pub async fn record_channel_clear_boundary(pool: Option<&PgPool>, channel_id: &str) -> Result<()> {
    record_boundary(pool, channel_id, None).await
}

async fn record_boundary(
    pool: Option<&PgPool>,
    channel_id: &str,
    context: Option<&RecentContextBoundary>,
) -> Result<()> {
    let pool = pool
        .ok_or_else(|| anyhow!("postgres pool is required to persist a channel clear boundary"))?;
    let tx = begin_channel_clear_boundary_tx(pool).await?;
    finish_boundary(tx, channel_id, context).await
}

pub async fn begin_channel_clear_boundary_tx(pool: &PgPool) -> Result<Transaction<'_, Postgres>> {
    pool.begin()
        .await
        .map_err(|error| anyhow!("begin channel clear boundary transaction failed: {error}"))
}

#[cfg(any(test, feature = "test-support"))]
pub async fn finish_channel_clear_boundary_tx(
    tx: Transaction<'_, Postgres>,
    channel_id: &str,
) -> Result<()> {
    finish_boundary(tx, channel_id, None).await
}

// An untagged context can be attributed to the current boundary only on the
// first clear. Legacy writers can advance later boundaries without replacing it.
macro_rules! unconsumed_recent_context {
    () => {
        "(clear_boundary.recent_context->'clear_generation' = to_jsonb(clear_boundary.clear_generation)
          OR (clear_boundary.clear_generation = 1
              AND NOT (clear_boundary.recent_context ? 'clear_generation')))
         AND NOT EXISTS (
             SELECT 1 FROM session_transcripts AS later
             WHERE later.channel_id = clear_boundary.channel_id AND later.channel_context
               AND later.id > clear_boundary.cleared_through_id
               AND later.created_at > clear_boundary.cleared_at
         )"
    };
}

async fn finish_boundary(
    mut tx: Transaction<'_, Postgres>,
    channel_id: &str,
    context: Option<&RecentContextBoundary>,
) -> Result<()> {
    let channel_id = channel_id.trim();
    if channel_id.is_empty() {
        return Err(anyhow!(
            "channel clear boundary requires non-empty channel_id"
        ));
    }
    lock_channel_transcript_clear_fence(&mut tx, channel_id)
        .await
        .map_err(|error| anyhow!("lock channel clear boundary failed: {error}"))?;
    sqlx::query(concat!(
        "INSERT INTO channel_session_clear_boundaries AS clear_boundary (
             channel_id, cleared_at, cleared_through_id, clear_generation, recent_context
         )
         SELECT $1, NOW(), COALESCE(MAX(id), 0), 1,
                $2::jsonb || jsonb_build_object('clear_generation', 1)
           FROM session_transcripts
          WHERE channel_id = $1
         ON CONFLICT (channel_id) DO UPDATE SET
             cleared_at = GREATEST(
                 clear_boundary.cleared_at,
                 EXCLUDED.cleared_at
             ),
             cleared_through_id = GREATEST(
                 clear_boundary.cleared_through_id,
                 EXCLUDED.cleared_through_id
             ),
             clear_generation = clear_boundary.clear_generation + 1,
             recent_context = CASE
                 WHEN EXCLUDED.recent_context IS NOT NULL
                   AND EXCLUDED.recent_context->>'previous_session' IS NULL
                   AND clear_boundary.recent_context->>'previous_session' IS NOT NULL
                   AND ",
        unconsumed_recent_context!(),
        " THEN jsonb_set(EXCLUDED.recent_context, '{previous_session}',
                         clear_boundary.recent_context->'previous_session')
                 ELSE EXCLUDED.recent_context
             END || jsonb_build_object('clear_generation', clear_boundary.clear_generation + 1)"
    ))
    .bind(channel_id)
    .bind(context.map(Json))
    .execute(&mut *tx)
    .await
    .map_err(|error| anyhow!("record channel clear boundary failed: {error}"))?;
    tx.commit()
        .await
        .map_err(|error| anyhow!("commit channel clear boundary failed: {error}"))?;
    Ok(())
}

// Both halves of the read use the same committed boundary generation and transcript snapshot.
pub(super) const FETCH_RECENT_CHANNEL_PAIRS_SQL: &str = concat!(
    "
    WITH scope AS (
        SELECT clear_boundary.cleared_at, clear_boundary.cleared_through_id,
               CASE WHEN $3 AND ",
    unconsumed_recent_context!(),
    " THEN clear_boundary.recent_context END AS recent_context
        FROM (VALUES ($1::text)) AS channel(id)
        LEFT JOIN channel_session_clear_boundaries AS clear_boundary
          ON clear_boundary.channel_id = channel.id
    )
    SELECT scope.recent_context, pair.user_message, pair.assistant_message
    FROM scope LEFT JOIN LATERAL (
        SELECT transcript.user_message, transcript.assistant_message,
               transcript.created_at, transcript.id
        FROM session_transcripts AS transcript
        WHERE transcript.channel_id = $1 AND transcript.channel_context
          AND BTRIM(transcript.user_message) <> ''
          AND BTRIM(transcript.assistant_message) <> ''
          AND CASE WHEN scope.recent_context IS NOT NULL
              THEN transcript.id <= scope.cleared_through_id
              ELSE (scope.cleared_through_id IS NULL OR transcript.id > scope.cleared_through_id)
                AND (scope.cleared_at IS NULL OR transcript.created_at > scope.cleared_at)
              END
        ORDER BY transcript.created_at DESC, transcript.id DESC
        LIMIT $2
    ) AS pair ON TRUE
    ORDER BY pair.created_at DESC, pair.id DESC"
);

pub async fn fetch_recent_channel_prompt_context(
    pool: &PgPool,
    channel_id: &str,
    limit: u64,
) -> Result<(Vec<ChannelTranscriptPair>, Option<RecentContextBoundary>)> {
    fetch_recent_channel_context(pool, channel_id, limit, true).await
}

pub(super) async fn fetch_recent_channel_context(
    pool: &PgPool,
    channel_id: &str,
    limit: u64,
    include_boundary: bool,
) -> Result<(Vec<ChannelTranscriptPair>, Option<RecentContextBoundary>)> {
    type Row = (
        Option<Json<RecentContextBoundary>>,
        Option<String>,
        Option<String>,
    );
    let rows = sqlx::query_as::<_, Row>(FETCH_RECENT_CHANNEL_PAIRS_SQL)
        .bind(channel_id)
        .bind(limit.min(i64::MAX as u64) as i64)
        .bind(include_boundary)
        .fetch_all(pool)
        .await
        .map_err(|error| anyhow!("recent channel transcript lookup failed: {error}"))?;
    let boundary = rows
        .first()
        .and_then(|row| row.0.as_ref())
        .map(|value| value.0.clone());
    let pairs = rows
        .into_iter()
        .filter_map(|(_, user_message, assistant_message)| {
            Some(ChannelTranscriptPair {
                user_message: user_message?,
                assistant_message: assistant_message?,
            })
        })
        .collect();
    Ok((chronological_channel_pairs_from_desc(pairs), boundary))
}
