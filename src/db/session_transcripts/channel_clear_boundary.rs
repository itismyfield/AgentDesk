use anyhow::{Result, anyhow};
use sqlx::{PgPool, types::Json};

use super::{
    ChannelTranscriptPair, begin_channel_clear_boundary_tx, lock_channel_transcript_clear_fence,
};

pub const SESSION_ROTATION_ATTEMPTS: u8 = 3;

tokio::task_local! {
    static FRESH_CHANNEL: String;
    static CLEAR_REQUEST: u64;
}

use crate::db::agents::discord_floor_at;

pub fn clear_request_floor() -> u64 {
    CLEAR_REQUEST
        .try_with(|&id| id)
        .unwrap_or_else(|_| discord_floor_at(chrono::Utc::now()))
}

pub fn at_clear_request<T>(
    floor: u64,
    clear: impl std::future::Future<Output = T>,
) -> impl std::future::Future<Output = T> {
    CLEAR_REQUEST.scope(floor, Box::pin(clear))
}

pub async fn without_context_restore<T>(
    channel_id: String,
    clear: impl std::future::Future<Output = T>,
) -> T {
    FRESH_CHANNEL.scope(channel_id, clear).await
}

mod model {
    use serde::{Deserialize, Serialize};
    use std::path::PathBuf;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RecentContextBoundaryKind {
        Cleared,
        ContextSevered,
        ResumeFailed,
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
}
pub use model::{PreviousProviderSession, RecentContextBoundary, RecentContextBoundaryKind};

macro_rules! pending_generation {
    ($offset:literal) => {
        concat!("(boundary.recent_context->'clear_generation' = to_jsonb(boundary.clear_generation)
          OR (boundary.clear_generation = 1 AND NOT (boundary.recent_context ? 'clear_generation')))
         AND NOT EXISTS (
             SELECT 1 FROM transcript_records AS later
             WHERE later.channel_id = boundary.channel_id AND later.channel_context
               AND later.id > COALESCE((boundary.recent_context->>'through_id')::bigint,
                                       boundary.cleared_through_id)
               AND later.created_at > boundary.cleared_at
         ", $offset, ")")
    };
}

macro_rules! pending_context {
    () => {
        concat!(
            pending_generation!(""),
            " AND NOT (boundary.recent_context ? 'skip_restore')"
        )
    };
}

pub async fn record_recent_context_boundary(
    pool: Option<&PgPool>,
    channel_id: &str,
    context: &RecentContextBoundary,
) -> Result<()> {
    let pool = pool
        .ok_or_else(|| anyhow!("postgres pool is required to persist a channel clear boundary"))?;
    let id = channel_id.trim();
    anyhow::ensure!(
        !id.is_empty(),
        "channel clear boundary requires non-empty channel_id"
    );
    let context = serde_json::to_value(context)?;
    record_boundary(pool, id, context, Origin::Request).await
}

enum Origin<'a> {
    Request,
    Deferred(&'a str),
    Terminal(chrono::DateTime<chrono::Utc>),
}

pub async fn defer_channel_clear(
    pool: &PgPool,
    channel: u64,
    provider: &str,
    previous_session: Option<PreviousProviderSession>,
) -> Result<()> {
    let id = channel.to_string();
    let context = cleared(previous_session)?;
    record_boundary(pool, &id, context, Origin::Deferred(provider)).await
}

pub async fn record_terminal_clear(
    pool: &PgPool,
    channel: u64,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    record_boundary(
        pool,
        &channel.to_string(),
        cleared(None)?,
        Origin::Terminal(at),
    )
    .await
}

fn cleared(
    previous_session: Option<PreviousProviderSession>,
) -> serde_json::Result<serde_json::Value> {
    serde_json::to_value(RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session,
    })
}

async fn record_boundary(
    pool: &PgPool,
    channel_id: &str,
    context: serde_json::Value,
    origin: Origin<'_>,
) -> Result<()> {
    let floor = clear_request_floor();
    let mut tx = begin_channel_clear_boundary_tx(pool).await?;
    write_boundary(&mut tx, channel_id, context, floor, origin).await?;
    tx.commit()
        .await
        .map_err(|error| anyhow!("commit channel clear boundary failed: {error}"))
}

pub(crate) async fn record_idle_boundary(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    channel: &str,
    row: i64,
    previous: &PreviousProviderSession,
    inline: bool,
) -> Result<()> {
    use crate::db::postgres::shared_config::{Setting, TERMINAL_MOVE};
    let context = serde_json::json!({
        "kind": RecentContextBoundaryKind::ContextSevered, "previous_session": previous,
        "idle_row": row, "idle_inline": inline
    });
    lock_channel_transcript_clear_fence(tx, channel).await?;
    Setting("channel_ai", channel).lock_preference(tx).await?;
    persist_context_boundary_tx(tx, channel, context, clear_request_floor(), Origin::Request)
        .await?;
    Setting(TERMINAL_MOVE, channel)
        .merge(&mut **tx, serde_json::json!({"resume":null}))
        .await?;
    Ok(())
}

pub async fn idle_previous(
    pool: &PgPool,
    row: i64,
) -> sqlx::Result<Option<PreviousProviderSession>> {
    sqlx::query_scalar::<_, Json<PreviousProviderSession>>(concat!(
        "SELECT boundary.recent_context->'previous_session' FROM channel_session_clear_boundaries boundary
         JOIN sessions s ON s.channel_id=boundary.channel_id AND boundary.recent_context->'idle_row'=to_jsonb(s.id)
         WHERE s.id=$1 AND boundary.recent_context->'previous_session'->>'provider'=s.provider
           AND boundary.recent_context->'previous_session'->>'session_id' IS DISTINCT FROM COALESCE(s.raw_provider_session_id, s.claude_session_id) AND ",
        pending_generation!("OFFSET CASE WHEN boundary.recent_context->>'idle_inline'='true' THEN 1 ELSE 0 END")
    )).bind(row).fetch_optional(pool).await.map(|previous| previous.map(|v| v.0))
}

pub async fn pending_idle(pool: &PgPool, channel: u64, key: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS(SELECT FROM channel_session_clear_boundaries boundary
         JOIN sessions s ON s.channel_id=boundary.channel_id
         WHERE boundary.channel_id=$1 AND s.session_key=$2 AND COALESCE(s.raw_provider_session_id, s.claude_session_id) IS NULL
           AND boundary.recent_context->'idle_row'=to_jsonb(s.id)
           AND boundary.recent_context->'previous_session'->>'provider'=s.provider AND ",
        pending_generation!(""), ")"
    )).bind(channel.to_string()).bind(key).fetch_one(pool).await
}

async fn write_boundary(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    channel_id: &str,
    context: serde_json::Value,
    floor: u64,
    origin: Origin<'_>,
) -> Result<()> {
    lock_channel_transcript_clear_fence(tx, channel_id)
        .await
        .map_err(|error| anyhow!("lock channel clear boundary failed: {error}"))?;
    persist_context_boundary_tx(tx, channel_id, context, floor, origin).await
}

pub(crate) async fn record_native_context_boundary_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    channel_id: &str,
    request: uuid::Uuid,
    previous_session: Option<PreviousProviderSession>,
) -> Result<()> {
    let mut context = cleared(previous_session)?;
    context["native_clear_request"] = serde_json::to_value(request)?;
    let floor = clear_request_floor();
    persist_context_boundary_tx(tx, channel_id, context, floor, Origin::Request).await
}

async fn persist_context_boundary_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    channel_id: &str,
    mut context: serde_json::Value,
    floor: u64,
    origin: Origin<'_>,
) -> Result<()> {
    let mut terminal_at = None;
    if context["kind"] == "cleared"
        && let Ok(channel) = channel_id.parse::<u64>()
    {
        use crate::db::postgres::shared_config::Setting;
        let address = Setting("channel_ai", channel_id);
        let saved = address.lock_preference(&mut **tx).await?;
        let mut state: serde_json::Value = serde_json::from_str(saved.as_deref().unwrap_or("{}"))?;
        let prior = crate::db::agents::channel_clear_floor(&mut **tx, channel, &state).await?;
        let requested = match origin {
            Origin::Terminal(at) => {
                let id = discord_floor_at(at);
                if id <= prior {
                    return Ok(());
                }
                terminal_at = Some(at);
                id
            }
            Origin::Deferred(provider) => {
                state["reset"][provider] = true.into();
                floor
            }
            Origin::Request => floor,
        };
        if requested == prior
            && state["floor"] == requested
            && CLEAR_REQUEST.try_with(|_| ()).is_ok()
        {
            if matches!(origin, Origin::Deferred(_)) {
                address.put(&mut **tx, &state.to_string(), true).await?;
            }
            if !context["previous_session"].is_null() {
                sqlx::query(
                    "UPDATE channel_session_clear_boundaries b
                     SET recent_context = b.recent_context || ($2::jsonb - 'kind')
                     WHERE b.channel_id = $1 AND b.recent_context->>'kind' = 'cleared'
                       AND b.recent_context->>'previous_session' IS NULL
                       AND $2::jsonb #>> '{previous_session,provider}' = (
                           SELECT provider FROM transcript_records
                           WHERE channel_id = $1 AND channel_context AND id <= b.cleared_through_id
                             AND BTRIM(assistant_message) <> ''
                           ORDER BY created_at DESC, id DESC LIMIT 1)",
                )
                .bind(channel_id)
                .bind(context)
                .execute(&mut **tx)
                .await?;
            }
            return Ok(());
        }
        crate::db::agents::clear_auto_assignment(&mut state);
        state["floor"] = prior.max(requested).into();
        state["floor_from_input"] = false.into();
        state["read"] = serde_json::Value::Null;
        address.put(&mut **tx, &state.to_string(), true).await?;
    }
    if FRESH_CHANNEL
        .try_with(|id| id == channel_id)
        .unwrap_or(false)
    {
        context["skip_restore"] = true.into();
    } else if context["kind"] == "cleared" {
        crate::db::postgres::shared_config::delete_waiting_rotations(
            &mut **tx,
            &format!("{channel_id}:"),
            i32::from(SESSION_ROTATION_ATTEMPTS),
        )
        .await
        .map_err(|error| anyhow!("discard waiting session rotations failed: {error}"))?;
    }
    sqlx::query(concat!(
        "WITH frontier AS (
             SELECT COALESCE(MAX(id), 0) AS through_id, $2::jsonb->>'kind' = 'cleared' AS clearing
             FROM transcript_records WHERE channel_id = $1 AND ($3::timestamptz IS NULL OR created_at <= $3)
         )
         INSERT INTO channel_session_clear_boundaries AS boundary
             (channel_id, cleared_at, cleared_through_id, clear_generation, recent_context)
         SELECT $1, CASE WHEN clearing THEN COALESCE($3, NOW()) ELSE TIMESTAMPTZ 'epoch' END,
                CASE WHEN clearing THEN through_id ELSE 0 END, clearing::int,
                $2::jsonb || jsonb_build_object('clear_generation', clearing::int)
                  || CASE WHEN clearing THEN '{}'::jsonb
                          ELSE jsonb_build_object('through_id', through_id) END
         FROM frontier
         ON CONFLICT (channel_id) DO UPDATE SET
             cleared_at = CASE WHEN EXCLUDED.clear_generation = 0 THEN boundary.cleared_at
                               ELSE GREATEST(boundary.cleared_at, EXCLUDED.cleared_at) END,
             cleared_through_id = GREATEST(boundary.cleared_through_id, EXCLUDED.cleared_through_id),
             clear_generation = boundary.clear_generation + EXCLUDED.clear_generation,
             recent_context = EXCLUDED.recent_context
                 || jsonb_build_object('clear_generation', boundary.clear_generation + EXCLUDED.clear_generation)
                 || CASE WHEN EXCLUDED.recent_context ? 'idle_row' AND boundary.recent_context ? 'skip_restore' AND ",
        pending_generation!(""),
        " THEN jsonb_build_object('skip_restore', true)
               WHEN ",
        pending_context!(),
        " THEN jsonb_build_object(
                   'previous_session', COALESCE(NULLIF(EXCLUDED.recent_context->'previous_session', 'null'::jsonb),
                                                boundary.recent_context->'previous_session'))
               || CASE WHEN EXCLUDED.clear_generation = 0
                        AND (boundary.recent_context->>'kind' = 'cleared'
                             OR boundary.recent_context->>'carry_clear' = 'true')
                       THEN jsonb_build_object('carry_clear', true) ELSE '{}'::jsonb END
               ELSE '{}'::jsonb END"
    ))
    .bind(channel_id)
    .bind(context)
    .bind(terminal_at)
    .execute(&mut **tx)
    .await
    .map_err(|error| anyhow!("record channel clear boundary failed: {error}"))?;
    Ok(())
}

pub async fn fetch_recent_channel_prompt_context(
    pool: &PgPool,
    channel_id: &str,
    limit: u64,
) -> Result<(Vec<ChannelTranscriptPair>, Option<RecentContextBoundary>)> {
    fetch_channel_context(pool, channel_id, limit, false, None)
        .await
        .map(|(pairs, boundary, _)| (pairs, boundary))
}

pub async fn fetch_channel_prompt_since_clear(
    pool: &PgPool,
    channel_id: &str,
    limit: u64,
) -> Result<(Vec<ChannelTranscriptPair>, Option<RecentContextBoundary>)> {
    fetch_channel_context(pool, channel_id, limit, true, None)
        .await
        .map(|(pairs, boundary, _)| (pairs, boundary))
}

pub struct ClosedChannelPrompt {
    pub channel_id: String,
    pub pairs: Vec<ChannelTranscriptPair>,
    pub lookup_turn: String,
}

pub async fn take_closed_channel_prompt(
    pool: &PgPool,
    agent: &str,
    target: &str,
    bound: &[String],
    limit: u64,
) -> Result<Option<ClosedChannelPrompt>> {
    let Some((cutover, sources)) =
        sqlx::query_as::<_, (chrono::DateTime<chrono::Utc>, Vec<String>)>(
            "DELETE FROM kv_meta WHERE setting_name = 'i12551_handover' AND scope_key = $1
         RETURNING (value::jsonb->>'moved_at')::timestamptz,
                   ARRAY(SELECT jsonb_array_elements_text(value::jsonb->'sources'))",
        )
        .bind(format!("{target}:{agent}"))
        .fetch_optional(pool)
        .await?
    else {
        return Ok(None);
    };
    let Some(channel_id) = sqlx::query_scalar::<_, String>(
        "SELECT t.channel_id FROM transcript_records t
         WHERE t.agent_id = $1 AND t.channel_context AND t.created_at < $4
           AND BTRIM(t.user_message) <> '' AND BTRIM(t.assistant_message) <> ''
           AND t.channel_id = ANY($2::text[]) AND t.channel_id <> ALL($3::text[])
           AND NOT EXISTS (SELECT FROM transcript_records d
                           WHERE d.agent_id = $1 AND d.channel_id = $5 AND d.channel_context AND d.created_at >= $4)
           AND NOT EXISTS (SELECT FROM turns WHERE turn_id = t.turn_id AND NULLIF(thread_id, '') IS NOT NULL)
           AND NOT EXISTS (SELECT FROM turns_archive WHERE turn_id = t.turn_id AND NULLIF(thread_id, '') IS NOT NULL)
         ORDER BY t.created_at DESC, t.id DESC LIMIT 1",
    )
    .bind(agent)
    .bind(sources)
    .bind(bound)
    .bind(cutover)
    .bind(target)
    .fetch_optional(pool)
    .await? else {
        return Ok(None);
    };
    let (mut pairs, _, turn) = fetch_channel_context(
        pool,
        &channel_id,
        limit.saturating_add(1),
        true,
        Some((agent, target, cutover)),
    )
    .await?;
    if pairs.len() > limit as usize {
        pairs.remove(0);
    }
    Ok(turn.map(|lookup_turn| ClosedChannelPrompt {
        channel_id,
        pairs,
        lookup_turn,
    }))
}

async fn fetch_channel_context(
    pool: &PgPool,
    channel_id: &str,
    limit: u64,
    since_clear: bool,
    moved: Option<(&str, &str, chrono::DateTime<chrono::Utc>)>,
) -> Result<(
    Vec<ChannelTranscriptPair>,
    Option<RecentContextBoundary>,
    Option<String>,
)> {
    type Row = (
        Option<Json<RecentContextBoundary>>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(concat!(
        "WITH scope AS (
             SELECT boundary.cleared_at, boundary.cleared_through_id,
                    CASE WHEN $3 AND boundary.cleared_at > TIMESTAMPTZ 'epoch'
                              AND NOT EXISTS (
                                  SELECT 1 FROM transcript_records AS later
                                  WHERE later.channel_id = boundary.channel_id AND later.channel_context
                                    AND later.id > boundary.cleared_through_id
                                    AND later.created_at > boundary.cleared_at
                              )
                         THEN jsonb_build_object('kind', 'cleared')
                         WHEN ",
        pending_context!(),
        " THEN CASE WHEN $3 AND boundary.recent_context->>'carry_clear' = 'true'
                     THEN jsonb_build_object('kind', 'cleared')
                     ELSE boundary.recent_context END END AS recent_context
             FROM (VALUES ($1::text)) AS channel(id)
             LEFT JOIN channel_session_clear_boundaries AS boundary
               ON boundary.channel_id = channel.id
         )
         SELECT scope.recent_context, pair.user_message, pair.assistant_message, pair.turn_id
         FROM scope LEFT JOIN LATERAL (
             SELECT transcript.user_message, transcript.assistant_message, transcript.turn_id,
                    transcript.created_at, transcript.id
             FROM transcript_records AS transcript
             WHERE transcript.channel_id = $1 AND transcript.channel_context
               AND ($4::text IS NULL OR (transcript.agent_id = $4 AND transcript.created_at < $6))
               AND NOT EXISTS (SELECT FROM channel_session_clear_boundaries d
                               WHERE d.channel_id = $5 AND d.cleared_at >= transcript.created_at)
               AND BTRIM(transcript.user_message) <> ''
               AND BTRIM(transcript.assistant_message) <> ''
               AND CASE WHEN scope.recent_context->>'kind' = 'cleared'
                          OR scope.recent_context->>'carry_clear' = 'true'
                   THEN NOT $3 AND transcript.id <= scope.cleared_through_id
                   ELSE (scope.cleared_through_id IS NULL OR transcript.id > scope.cleared_through_id)
                     AND (scope.cleared_at IS NULL OR transcript.created_at > scope.cleared_at)
                     AND (scope.recent_context IS NULL
                          OR transcript.id <= (scope.recent_context->>'through_id')::bigint)
               END
             ORDER BY transcript.created_at DESC, transcript.id DESC
             LIMIT $2
         ) AS pair ON TRUE
         ORDER BY pair.created_at DESC, pair.id DESC"
    ))
    .bind(channel_id)
    .bind(limit.min(i64::MAX as u64) as i64)
    .bind(since_clear)
    .bind(moved.map(|m| m.0))
    .bind(moved.map(|m| m.1))
    .bind(moved.map(|m| m.2))
    .fetch_all(pool)
    .await
    .map_err(|error| anyhow!("recent channel prompt context lookup failed: {error}"))?;
    let context = rows.first().and_then(|r| r.0.clone());
    let lookup = rows.last().and_then(|r| r.3.clone());
    let pairs = rows
        .into_iter()
        .rev()
        .filter_map(|(_, user_message, assistant_message, _)| {
            Some(ChannelTranscriptPair {
                user_message: user_message?,
                assistant_message: assistant_message?,
            })
        })
        .collect();
    Ok((pairs, context.map(|Json(context)| context), lookup))
}

pub async fn channel_edit_inputs(
    pool: &PgPool,
    channel: u64,
    provider: &str,
    turns: &[String],
) -> Result<Vec<(String, String, String)>> {
    Ok(sqlx::query_as(
        "SELECT s.cwd, e->>'tool_name', e->>'content'
         FROM transcript_records t
         LEFT JOIN session_key_aliases a ON a.session_key = t.session_key
         JOIN sessions s ON (s.session_key = t.session_key OR s.id = a.session_id)
           AND s.provider = t.provider AND COALESCE(NULLIF(s.thread_channel_id, ''), s.channel_id) = t.channel_id
           AND s.cwd IS NOT NULL AND s.cwd <> ''
         LEFT JOIN channel_session_clear_boundaries b ON b.channel_id = t.channel_id
         CROSS JOIN LATERAL jsonb_array_elements(
             CASE WHEN jsonb_typeof(t.events_json) = 'array' THEN t.events_json ELSE '[]'::jsonb END
         ) WITH ORDINALITY AS input(e, seq)
         WHERE t.channel_id = $1 AND t.channel_context AND t.provider <> $2 AND t.turn_id = ANY($3)
           AND (b.cleared_through_id IS NULL OR t.id > b.cleared_through_id)
           AND (b.cleared_at IS NULL OR t.created_at > b.cleared_at)
           AND e->>'kind' = 'tool_use' AND e->>'content' IS NOT NULL
           AND e->>'span_id' IS NOT NULL AND e->>'is_error' = 'false' AND e->>'status' = 'success'
           AND (lower(e->>'tool_name') IN ('edit','write','multiedit','multi_edit','notebookedit',
                  'edit_file','write_file','apply_patch','functions.apply_patch')
                OR (lower(e->>'tool_name') IN ('exec','functions.exec') AND e->>'content' LIKE '%apply_patch%'))
         ORDER BY t.created_at DESC, t.id DESC, seq DESC",
    )
    .bind(channel.to_string())
    .bind(provider)
    .bind(turns)
    .fetch_all(pool)
    .await?)
}
