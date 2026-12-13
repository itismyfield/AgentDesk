use sqlx::{PgPool, Row as SqlxRow};

use crate::db::dispatches::{
    SlotThreadBinding, lock_slot_pg_tx, slot_has_active_dispatch_excluding_pg_tx,
};
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::services::discord::health::health_port::{
    ManagedResetPort, SlotResetVerdict, SlotRowGuard, SlotRuntimeHealth,
};

const SLOT_THREAD_RESET_SESSION_INFO: &str = "Slot thread reset";

/// The statuses a slot reset idles; the host check reads the same rows.
const SLOT_RESET_STATUSES: [&str; 5] = [
    "turn_active",
    "awaiting_bg",
    "awaiting_user",
    "working",
    "idle",
];

#[derive(Debug, Clone)]
struct RuntimeSlotClearTarget {
    provider_name: String,
    thread_channel_id: u64,
    session_key: Option<String>,
}

/// The row a thread's runtime clear is chosen from, as stored, whatever its status.
#[derive(Debug, Clone)]
struct SlotThreadRow {
    thread_channel_id: u64,
    provider: Option<String>,
    session_key: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct SlotClearTarget {
    thread_channel_ids: Vec<u64>,
    /// Kept even when no runtime target can be built from it, so the host check still reads it.
    selected_rows: Vec<SlotThreadRow>,
    runtime_targets: Vec<RuntimeSlotClearTarget>,
}

fn parse_slot_thread_channel_ids_from_value(value: &serde_json::Value) -> Vec<u64> {
    let mut thread_channel_ids = value
        .as_object()
        .map(|map| {
            map.values()
                .filter_map(|value| {
                    value
                        .as_str()
                        .and_then(|raw| raw.trim().parse::<u64>().ok())
                        .or_else(|| value.as_u64())
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    thread_channel_ids.sort_unstable();
    thread_channel_ids.dedup();
    thread_channel_ids
}

async fn build_slot_clear_target_pg(
    pool: &PgPool,
    agent_id: &str,
    slot_index: i64,
) -> Result<SlotClearTarget, String> {
    let raw_map = sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT COALESCE(thread_id_map, '{}'::jsonb)
         FROM auto_queue_slots
         WHERE agent_id = $1 AND slot_index = $2",
    )
    .bind(agent_id)
    .bind(slot_index)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load postgres slot map for {agent_id}:{slot_index}: {error}"))?
    .flatten()
    .unwrap_or_else(|| serde_json::json!({}));

    let thread_channel_ids = parse_slot_thread_channel_ids_from_value(&raw_map);
    let mut selected_rows = Vec::with_capacity(thread_channel_ids.len());
    let mut runtime_targets = Vec::with_capacity(thread_channel_ids.len());

    for thread_channel_id in &thread_channel_ids {
        let row = sqlx::query(
            "SELECT provider, session_key
             FROM sessions
             WHERE thread_channel_id = $1
             ORDER BY CASE status WHEN 'turn_active' THEN 0 WHEN 'working' THEN 0 WHEN 'awaiting_bg' THEN 1 WHEN 'awaiting_user' THEN 2 WHEN 'idle' THEN 3 ELSE 4 END,
                      COALESCE(last_heartbeat, created_at) DESC,
                      id DESC
             LIMIT 1",
        )
        .bind(thread_channel_id.to_string())
        .fetch_optional(pool)
        .await
        .map_err(|error| {
            format!(
                "load postgres slot runtime target for {agent_id}:{slot_index}:{thread_channel_id}: {error}"
            )
        })?;
        let Some(row) = row else {
            continue;
        };
        let session_key = row
            .try_get::<Option<String>, _>("session_key")
            .ok()
            .flatten();
        let provider = row.try_get::<Option<String>, _>("provider").ok().flatten();
        selected_rows.push(SlotThreadRow {
            thread_channel_id: *thread_channel_id,
            provider: provider.clone(),
            session_key: session_key.clone(),
        });
        let provider_name = provider
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                // A row without a provider reads its own key; a new-format tail names none.
                crate::domain::session_identity::naming::recorded_provider(
                    None,
                    session_key.as_deref(),
                )
                .map(|provider| provider.as_str().to_string())
            });
        let Some(provider_name) = provider_name else {
            continue;
        };
        runtime_targets.push(RuntimeSlotClearTarget {
            provider_name,
            thread_channel_id: *thread_channel_id,
            session_key,
        });
    }

    Ok(SlotClearTarget {
        thread_channel_ids,
        selected_rows,
        runtime_targets,
    })
}

struct SlotCleanupOwner<'a> {
    agent_id: &'a str,
    slot_index: i64,
    run_ids: &'a [String],
}

async fn clear_slot_sessions_with_owner_pg(
    pool: &PgPool,
    thread_channel_ids: &[u64],
    owner: Option<SlotCleanupOwner<'_>>,
) -> Result<usize, String> {
    let mut thread_channel_ids = thread_channel_ids
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>();
    thread_channel_ids.sort_unstable();
    thread_channel_ids.dedup();
    if thread_channel_ids.is_empty() {
        return Ok(0);
    }

    let thread_count = thread_channel_ids.len();
    sqlx::query(
        "UPDATE sessions
         SET status = 'idle',
             active_dispatch_id = NULL,
             session_info = $1,
             claude_session_id = NULL,
             tokens = 0,
             last_heartbeat = NOW()
         WHERE thread_channel_id = ANY($2::TEXT[])
           AND hosted_execution IS NULL
           AND status = ANY($3::TEXT[])
           AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)
           AND ($4::TEXT IS NULL OR EXISTS (
               SELECT 1 FROM auto_queue_slots
               WHERE agent_id = $4 AND slot_index = $5
                 AND (assigned_run_id IS NULL OR assigned_run_id = ANY($6::TEXT[]))
           ))",
    )
    .bind(SLOT_THREAD_RESET_SESSION_INFO)
    .bind(&thread_channel_ids)
    .bind(&SLOT_RESET_STATUSES[..])
    .bind(owner.as_ref().map(|owner| owner.agent_id))
    .bind(owner.as_ref().map(|owner| owner.slot_index))
    .bind(owner.as_ref().map(|owner| owner.run_ids))
    .execute(pool)
    .await
    .map(|result| result.rows_affected() as usize)
    .map_err(|error| format!("clear postgres slot sessions for {thread_count} thread(s): {error}"))
}

pub async fn clear_slot_threads_for_slot_pg(
    row_guard: SlotRowGuard,
    health_registry: Option<SlotRuntimeHealth>,
    pool: &PgPool,
    agent_id: &str,
    slot_index: i64,
) -> Result<usize, String> {
    clear_slot_threads_pg(row_guard, health_registry, pool, agent_id, slot_index, None).await
}

pub async fn clear_slot_threads_for_runs_pg(
    row_guard: SlotRowGuard,
    health_registry: Option<SlotRuntimeHealth>,
    pool: &PgPool,
    agent_id: &str,
    slot_index: i64,
    run_ids: &[String],
) -> Result<usize, String> {
    clear_slot_threads_pg(
        row_guard,
        health_registry,
        pool,
        agent_id,
        slot_index,
        Some(run_ids),
    )
    .await
}

async fn clear_slot_threads_pg(
    row_guard: SlotRowGuard,
    health_registry: Option<SlotRuntimeHealth>,
    pool: &PgPool,
    agent_id: &str,
    slot_index: i64,
    run_ids: Option<&[String]>,
) -> Result<usize, String> {
    let target = build_slot_clear_target_pg(pool, agent_id, slot_index).await?;
    let registry = health_registry.as_deref();
    let (safe_to_clear_thread_ids, verdicts) =
        filter_safe_slot_thread_reset_targets(pool, row_guard, registry, &target).await?;
    #[cfg(any(test, feature = "test-support"))]
    for channel in &safe_to_clear_thread_ids {
        verified_clear_probe_tests::run_before_verified_clear_recheck_for_tests(*channel);
    }
    let cleared = clear_slot_sessions_with_owner_pg(
        pool,
        &safe_to_clear_thread_ids,
        run_ids.map(|run_ids| SlotCleanupOwner {
            agent_id,
            slot_index,
            run_ids,
        }),
    )
    .await?;
    if run_ids.is_some() && cleared == 0 {
        tracing::warn!(
            agent_id,
            slot_index,
            "[auto-queue] skipping slot thread clear: no eligible sessions or slot ownership changed"
        );
        return Ok(0);
    }

    if health_registry.is_some() {
        #[cfg(any(test, feature = "test-support"))]
        let slot_threads = target.thread_channel_ids.clone();
        tokio::spawn(async move {
            for verdict in verdicts {
                let thread = verdict.channel_id().get();
                // Runs on the target approved before the sessions update; nothing is judged again.
                let reset = verdict.apply().await;
                #[cfg(any(test, feature = "test-support"))]
                test_support::record_runtime_clear(thread, reset);
                #[cfg(not(any(test, feature = "test-support")))]
                let _ = (thread, reset);
            }
            #[cfg(any(test, feature = "test-support"))]
            test_support::record_runtime_clear_done(slot_threads);
        });
    }

    Ok(cleared)
}

pub(crate) async fn reset_slot_thread_bindings_pg(
    row_guard: SlotRowGuard,
    pool: &PgPool,
    agent_id: &str,
    slot_index: i64,
) -> Result<(usize, usize, usize), String> {
    reset_slot_thread_bindings_excluding_pg(row_guard, pool, agent_id, slot_index, None, None).await
}

pub async fn reset_slot_thread_bindings_excluding_pg(
    row_guard: SlotRowGuard,
    pool: &PgPool,
    agent_id: &str,
    slot_index: i64,
    exclude_dispatch_id: Option<&str>,
    exclude_entry_id: Option<&str>,
) -> Result<(usize, usize, usize), String> {
    rotate_slot_threads_pg(
        row_guard,
        pool,
        agent_id,
        slot_index,
        None,
        (exclude_dispatch_id, exclude_entry_id),
    )
    .await
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotThreadReset {
    Archive,
    Missing,
    Foreign,
}

pub(crate) async fn rotate_current_slot_thread_pg(
    row_guard: SlotRowGuard,
    pool: &PgPool,
    binding: &SlotThreadBinding,
    (parent, reset): (u64, SlotThreadReset),
    dispatch_id: &str,
    entry_id: Option<&str>,
) -> Result<bool, String> {
    let Some(thread) = binding.thread_id.as_deref() else {
        return Ok(false);
    };
    let (_, _, rotated) = rotate_slot_threads_pg(
        row_guard,
        pool,
        &binding.agent_id,
        binding.slot_index,
        Some((parent, thread, reset)),
        (Some(dispatch_id), entry_id),
    )
    .await?;
    Ok(rotated == 1)
}

pub struct ReleasedSlotThreads(Vec<u64>);

#[derive(PartialEq, sqlx::FromRow)]
struct RotationRow {
    id: i64,
    provider: Option<String>,
    session_key: Option<String>,
    channel_id: Option<String>,
    thread_channel_id: Option<String>,
    identity_kind: Option<String>,
    discord_token_hash: Option<String>,
    hosted_execution: Option<serde_json::Value>,
    status: Option<String>,
    claude_session_id: Option<String>,
    raw_provider_session_id: Option<String>,
    claude_session_id_recorded_at: Option<chrono::DateTime<chrono::Utc>>,
    raw_provider_transcript_len_watermark: Option<i64>,
    raw_provider_transcript_watermark_session_id: Option<String>,
    raw_provider_transcript_growth_proven: bool,
    provider_resume_fence: Option<serde_json::Value>,
    active_dispatch_id: Option<String>,
    replay_held: bool,
    turn_active: bool,
}

impl RotationRow {
    fn names(&self, thread: &str) -> bool {
        self.thread_channel_id.as_deref() == Some(thread)
            || (self.hosted_execution.is_some() && self.channel_id.as_deref() == Some(thread))
    }

    fn is_native(&self) -> bool {
        self.hosted_execution.is_some()
    }

    fn can_rotate(&self) -> bool {
        !self.replay_held
            && !self.turn_active
            && (!self.is_native() || self.active_dispatch_id.is_none())
    }

    fn clear_selector(&self) -> bool {
        self.is_native()
            || self
                .status
                .as_deref()
                .is_some_and(|status| SLOT_RESET_STATUSES.contains(&status))
    }
}

async fn rotation_rows_pg<'e>(
    conn: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    threads: &[String],
    lock: bool,
) -> Result<Vec<RotationRow>, String> {
    let lock_clause = if lock { " FOR UPDATE" } else { "" };
    let sql = format!(
        "SELECT id, provider, session_key, channel_id, thread_channel_id, identity_kind,
                discord_token_hash, hosted_execution, status, claude_session_id, raw_provider_session_id, claude_session_id_recorded_at,
                raw_provider_transcript_len_watermark, raw_provider_transcript_watermark_session_id,
                raw_provider_transcript_growth_proven, provider_resume_fence, active_dispatch_id,
                replay_session_held(current_replay_receipt_id, active_dispatch_id) AS replay_held,
                COALESCE(LOWER(status) IN ('turn_active', 'working')
                    AND COALESCE(last_heartbeat, created_at) > NOW() - INTERVAL '10 minutes', FALSE)
                    AS turn_active
         FROM sessions
         WHERE thread_channel_id = ANY($1::TEXT[])
            OR (channel_id = ANY($1::TEXT[]) AND hosted_execution IS NOT NULL)
         ORDER BY id{lock_clause}"
    );
    sqlx::query_as::<_, RotationRow>(sqlx::AssertSqlSafe(sql))
        .bind(threads.to_vec())
        .fetch_all(conn)
        .await
        .map_err(|error| format!("read slot rotation rows: {error}"))
}

fn slot_thread_id(value: &serde_json::Value) -> Option<u64> {
    value
        .as_str()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or_else(|| value.as_u64())
        .filter(|id| *id != 0)
}

async fn rotation_authorized(
    row_guard: SlotRowGuard,
    pool: &PgPool,
    threads: &[String],
    rows: &[RotationRow],
) -> Result<bool, String> {
    use crate::services::dispatches::thread_archive_defer::should_defer_thread_archive_pg;
    use crate::services::session_host::host_decision::host_decision_for_rows;
    for thread in threads {
        let selected = || rows.iter().filter(|row| row.names(thread));
        if selected().any(|row| !row.can_rotate())
            || should_defer_thread_archive_pg(Some(pool), thread).await?
        {
            return Ok(false);
        }
        let channel = thread.parse::<u64>().map_err(|e| e.to_string())?;
        if !selected().any(RotationRow::is_native)
            && host_decision_for_rows(pool, channel)
                .await
                .tmux_refusal()
                .is_some()
        {
            return Ok(false);
        }
        for row in selected() {
            let Some(key) = row.session_key.as_deref() else {
                return Ok(false);
            };
            let Some(name) = tmux_name_from_session_key(key) else {
                return Ok(false);
            };
            if row_guard(
                pool,
                row.provider.as_deref(),
                Some(thread),
                key,
                &name,
                "auto_queue_slot_reset",
            )
            .await
            .is_some()
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

type SlotSnapshot = (Option<String>, Option<i64>, Option<serde_json::Value>);

async fn rotation_slot_pg<'e>(
    conn: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    agent_id: &str,
    slot_index: i64,
    lock: bool,
) -> Result<Option<SlotSnapshot>, String> {
    let lock_clause = if lock { " FOR UPDATE" } else { "" };
    let sql = format!(
        "SELECT assigned_run_id, assigned_thread_group, thread_id_map
         FROM auto_queue_slots WHERE agent_id = $1 AND slot_index = $2{lock_clause}"
    );
    sqlx::query_as::<_, SlotSnapshot>(sqlx::AssertSqlSafe(sql))
        .bind(agent_id)
        .bind(slot_index)
        .fetch_optional(conn)
        .await
        .map_err(|error| format!("read slot ownership and map: {error}"))
}

async fn rotate_slot_threads_pg(
    row_guard: SlotRowGuard,
    pool: &PgPool,
    agent_id: &str,
    slot_index: i64,
    only_binding: Option<(u64, &str, SlotThreadReset)>,
    (exclude_dispatch, exclude_entry): (Option<&str>, Option<&str>),
) -> Result<(usize, usize, usize), String> {
    let slot = rotation_slot_pg(pool, agent_id, slot_index, false).await?;
    let old_map = slot
        .as_ref()
        .and_then(|(_, _, map)| map.as_ref())
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let Some(map) = old_map.as_object() else {
        return Err("slot thread map is not an object".into());
    };
    let selected = if let Some((parent, thread, _)) = only_binding {
        let id = thread.parse::<u64>().ok().filter(|id| *id != 0);
        if id.is_none() || map.get(&parent.to_string()).and_then(slot_thread_id) != id {
            return Ok((0, 0, 0));
        }
        id
    } else {
        None
    };
    let reset = only_binding.map_or(SlotThreadReset::Archive, |(_, _, reset)| reset);
    let detaching_parent = only_binding
        .filter(|_| reset == SlotThreadReset::Foreign)
        .map(|(parent, _, _)| parent.to_string());
    let mut remaining = map.clone();
    let mut threads = Vec::new();
    for (parent, value) in map {
        let id = slot_thread_id(value).ok_or("slot map names an invalid thread")?;
        if selected.is_none_or(|selected| id == selected)
            && detaching_parent
                .as_ref()
                .is_none_or(|bound_parent| parent == bound_parent)
        {
            threads.push(id);
            remaining.remove(parent);
        }
    }
    threads.sort_unstable();
    threads.dedup();
    let keys: Vec<_> = if reset == SlotThreadReset::Foreign {
        Vec::new()
    } else {
        threads.iter().map(u64::to_string).collect()
    };
    let observed = if keys.is_empty() {
        Vec::new()
    } else {
        rotation_rows_pg(pool, &keys, false).await?
    };
    let authorized = !threads.is_empty()
        && (reset == SlotThreadReset::Foreign
            || rotation_authorized(row_guard, pool, &keys, &observed).await?);

    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    lock_slot_pg_tx(&mut tx, agent_id, slot_index).await?;
    let locked_slot = rotation_slot_pg(&mut *tx, agent_id, slot_index, true).await?;
    if slot_has_active_dispatch_excluding_pg_tx(
        &mut tx,
        agent_id,
        slot_index,
        exclude_dispatch,
        exclude_entry,
    )
    .await?
    {
        return Err(format!(
            "slot {slot_index} for agent {agent_id} has active dispatch"
        ));
    }
    if !authorized || slot != locked_slot {
        return Ok((0, 0, 0));
    }
    if !keys.is_empty() && rotation_rows_pg(&mut *tx, &keys, true).await? != observed {
        return Ok((0, 0, 0));
    }
    let ids: Vec<_> = observed
        .iter()
        .filter(|row| row.clear_selector())
        .map(|row| row.id)
        .collect();
    if !ids.is_empty() {
        let updated = sqlx::query(
        "UPDATE sessions
         SET status = 'idle', active_dispatch_id = NULL, session_info = $1,
             claude_session_id = NULL, tokens = 0, last_heartbeat = NOW(),
             raw_provider_session_id = CASE WHEN hosted_execution IS NOT NULL
                                            THEN NULL ELSE raw_provider_session_id END,
             claude_session_id_recorded_at = CASE WHEN hosted_execution IS NOT NULL
                                                  THEN NULL ELSE claude_session_id_recorded_at END,
             raw_provider_transcript_len_watermark = CASE WHEN hosted_execution IS NOT NULL
                                                          THEN 0 ELSE raw_provider_transcript_len_watermark END,
             raw_provider_transcript_watermark_session_id = CASE WHEN hosted_execution IS NOT NULL
                                                                 THEN NULL ELSE raw_provider_transcript_watermark_session_id END,
             raw_provider_transcript_growth_proven = hosted_execution IS NULL AND raw_provider_transcript_growth_proven,
             provider_resume_fence = CASE WHEN hosted_execution IS NOT NULL AND provider = 'claude'
                                          THEN $3 ELSE provider_resume_fence END
         WHERE id = ANY($2::BIGINT[])
           AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)",
    )
    .bind(SLOT_THREAD_RESET_SESSION_INFO)
    .bind(&ids)
    .bind(crate::db::dispatched_sessions::provider_resume_fence::new_payload())
    .execute(&mut *tx)
    .await
    .map_err(|error| format!("clear exact slot sessions: {error}"))?;
        if updated.rows_affected() != ids.len() as u64 {
            return Ok((0, 0, 0));
        }
    }
    let released = sqlx::query(
        "UPDATE auto_queue_slots AS slot
         SET thread_id_map = $3, updated_at = NOW()
         WHERE slot.agent_id = $1 AND slot.slot_index = $2 AND slot.thread_id_map = $4
           AND NOT EXISTS (
               SELECT 1 FROM auto_queue_slots AS other,
                    LATERAL jsonb_each_text(CASE WHEN jsonb_typeof(other.thread_id_map) = 'object'
                                                THEN other.thread_id_map ELSE '{}'::jsonb END) AS m
                WHERE (other.agent_id, other.slot_index) <> (slot.agent_id, slot.slot_index)
                  AND btrim(m.value) = ANY($5::TEXT[])
           )",
    )
    .bind(agent_id)
    .bind(slot_index)
    .bind(serde_json::Value::Object(remaining))
    .bind(old_map)
    .bind(&keys)
    .execute(&mut *tx)
    .await
    .map_err(|error| format!("rotate exact slot map for {agent_id}:{slot_index}: {error}"))?;
    if released.rows_affected() != 1 {
        return Ok((0, 0, 0));
    }
    tx.commit().await.map_err(|error| error.to_string())?;
    if reset != SlotThreadReset::Archive {
        return Ok((0, ids.len(), 1));
    }
    let now = rotation_rows_pg(pool, &keys, false).await?;
    let mut archive = Vec::new();
    for (thread, key) in threads.into_iter().zip(&keys) {
        let authority = |rows: &[RotationRow]| {
            rows.iter()
                .filter(|row| row.names(key))
                .map(|row| {
                    (
                        row.id,
                        row.session_key.clone(),
                        row.hosted_execution.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        if authority(&observed) == authority(&now)
            && now
                .iter()
                .filter(|row| row.names(key))
                .all(RotationRow::can_rotate)
            && !crate::services::dispatches::thread_archive_defer::should_defer_thread_archive_pg(
                Some(pool),
                key,
            )
            .await?
        {
            archive.push(thread);
        }
    }
    let archived = archive_slot_threads(ReleasedSlotThreads(archive)).await?;
    Ok((archived, ids.len(), 1))
}

pub async fn archive_slot_threads(released: ReleasedSlotThreads) -> Result<usize, String> {
    use axum::http::StatusCode;
    let thread_channel_ids = &released.0;
    if thread_channel_ids.is_empty() {
        return Ok(0);
    }

    let Some(token) = crate::credential::read_bot_token(
        crate::domain::bot_role::UtilityBotRole::Announce.alias(),
    ) else {
        tracing::warn!(
            "[auto-queue] skipping archive_slot_threads: no announce bot token configured"
        );
        return Ok(0);
    };
    let client = reqwest::Client::new();
    let mut archived = 0usize;
    #[cfg(not(any(test, feature = "test-support")))]
    let discord_api_base = "https://discord.com/api/v10";
    #[cfg(any(test, feature = "test-support"))]
    let discord_api_base = crate::services::dispatches::discord_delivery::discord_api_base_url();

    for thread_channel_id in thread_channel_ids {
        let thread_url = format!("{discord_api_base}/channels/{thread_channel_id}");
        match client
            .patch(&thread_url)
            .header("Authorization", format!("Bot {}", token))
            .json(&serde_json::json!({"archived": true}))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() || resp.status() == StatusCode::NOT_FOUND => {
                archived += 1;
            }
            Ok(resp) if resp.status().is_client_error() => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                tracing::warn!(
                    thread_channel_id,
                    %status,
                    %body,
                    "[auto-queue] skipping archive_slot_threads on 4xx"
                );
            }
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                return Err(format!(
                    "failed to archive slot thread {thread_channel_id}: {status} {body}"
                ));
            }
            Err(err) => {
                return Err(format!(
                    "failed to archive slot thread {thread_channel_id}: {err}"
                ));
            }
        }
    }

    Ok(archived)
}

/// The threads a reset may change and, with a registry, the runtime-clear verdict of each; every
/// check only reads and finishes before the caller's first write.
async fn filter_safe_slot_thread_reset_targets(
    pool: &PgPool,
    row_guard: SlotRowGuard,
    registry: Option<&dyn ManagedResetPort>,
    target: &SlotClearTarget,
) -> Result<(Vec<u64>, Vec<Box<dyn SlotResetVerdict>>), String> {
    let (mut safe_to_reset, mut verdicts) = (Vec::new(), Vec::new());
    for thread_channel_id in &target.thread_channel_ids {
        let thread_id = thread_channel_id.to_string();
        let selected = target
            .selected_rows
            .iter()
            .find(|row| row.thread_channel_id == *thread_channel_id);
        // A Herdr host's thread, or one whose host is not decided, is kept whatever its rows say.
        // Every row of the thread decides it; no row at all goes on to the row checks below.
        let host_of = crate::services::session_host::host_decision::host_decision_for_rows;
        let host = match host_of(pool, *thread_channel_id).await.tmux_refusal() {
            Some(reason) => Some(reason),
            None => slot_thread_host_refusal(pool, row_guard, &thread_id, selected).await,
        };
        if let Some(reason) = host {
            tracing::warn!(
                "[auto-queue] skipping slot thread reset for {thread_channel_id}: {reason}"
            );
            continue;
        }
        let runtime_target = (target.runtime_targets.iter())
            .find(|runtime| runtime.thread_channel_id == *thread_channel_id);
        let verdict = match (registry, runtime_target) {
            (Some(registry), Some(runtime)) => {
                let channel = poise::serenity_prelude::ChannelId::new(*thread_channel_id);
                let key = runtime.session_key.as_deref();
                registry
                    .managed_reset_verdict(&runtime.provider_name, channel, key)
                    .await
            }
            _ => None,
        };
        if let Some(reason) = verdict.as_ref().and_then(|verdict| verdict.refusal()) {
            tracing::warn!(
                "[auto-queue] skipping slot thread reset for {thread_channel_id}: {reason}"
            );
            continue;
        }
        match crate::services::dispatches::thread_archive_defer::should_defer_thread_archive_pg(
            Some(pool),
            &thread_id,
        )
        .await
        {
            Ok(true) => {
                tracing::warn!(
                    "[auto-queue] skipping slot thread reset for {thread_channel_id}: active turn or fresh inflight still present"
                );
            }
            Ok(false) => {
                safe_to_reset.push(*thread_channel_id);
                verdicts.extend(verdict);
            }
            Err(err) => {
                tracing::warn!(
                    "[auto-queue] skipping slot thread reset for {thread_channel_id}: active-check failed: {err}"
                );
            }
        }
    }
    Ok((safe_to_reset, verdicts))
}

/// Why a slot thread may not be reset: every row the reset idles and the row its runtime
/// clear is chosen from must each be a confirmed legacy tmux session.
async fn slot_thread_host_refusal(
    pool: &PgPool,
    row_guard: SlotRowGuard,
    thread_id: &str,
    selected: Option<&SlotThreadRow>,
) -> Option<String> {
    let rows = sqlx::query_as::<_, (Option<String>, Option<String>, bool)>(
        "SELECT provider, session_key,
                hosted_execution IS NOT NULL OR
                replay_session_held(current_replay_receipt_id, active_dispatch_id)
         FROM sessions
         WHERE (thread_channel_id = $1 AND (status = ANY($2::TEXT[]) OR hosted_execution IS NOT NULL))
            OR (channel_id = $1 AND hosted_execution IS NOT NULL)",
    )
    .bind(thread_id)
    .bind(&SLOT_RESET_STATUSES[..])
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return Some(format!("read the thread's sessions: {error}")),
    };
    // A session whose started attempt is held keeps its provider session and runtime.
    if rows.iter().any(|(_, _, held)| *held) {
        return Some("a session holds a started attempt whose replay is held".to_string());
    }
    let rows = rows.into_iter().map(|(provider, key, _)| (provider, key));
    let selected = selected.map(|row| (row.provider.clone(), row.session_key.clone()));
    for (provider, session_key) in rows.chain(selected) {
        let Some(key) = session_key else {
            return Some("a session row holds no session key".to_string());
        };
        let Some(name) = tmux_name_from_session_key(&key) else {
            return Some(format!("`{key}` names no tmux session"));
        };
        let (provider, caller) = (provider.as_deref(), "auto_queue_slot_reset");
        let refused = row_guard(pool, provider, Some(thread_id), &key, &name, caller).await;
        if refused.is_some() {
            return refused;
        }
    }
    None
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
#[path = "runtime/clear_slot_sessions_pg_tests.rs"]
mod clear_slot_sessions_pg_tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "runtime/verified_clear_probe_tests.rs"]
pub mod verified_clear_probe_tests;
