//! Durable custody of Discord audit metadata while the audit sink is unavailable.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::Mutex as AsyncMutex;

const MAX_MEMORY_FALLBACK_PER_DB: usize = 4_096;

static MEMORY_FALLBACK: LazyLock<AsyncMutex<HashMap<u64, Vec<SpooledEvent>>>> =
    LazyLock::new(|| AsyncMutex::new(HashMap::new()));

pub struct Event<'a> {
    pub key: &'a str,
    pub entity_type: &'static str,
    pub entity_id: &'a str,
    pub action: &'static str,
    pub actor: &'a str,
    pub detail: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageOutcome {
    Staged,
    Spooled,
}

#[derive(Clone, Serialize, Deserialize)]
struct SpooledEvent {
    spool_id: String,
    key: String,
    entity_type: String,
    entity_id: String,
    action: String,
    actor: String,
    detail: Value,
    recorded_at: DateTime<Utc>,
}

fn is_lock_timeout(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|db_error| db_error.code())
        .as_deref()
        == Some("55P03")
}

/// A clear can refine its initial partial outcome and resolved session target. Its actor stays fixed.
pub async fn stage(pool: &PgPool, event: Event<'_>) -> Result<StageOutcome, String> {
    let first_error = match stage_once(pool, &event, None).await {
        Ok(()) => return Ok(StageOutcome::Staged),
        Err(error) => error,
    };
    let final_error = if is_lock_timeout(&first_error) {
        first_error
    } else {
        // The first statement may have committed before the connection failed.
        // Reuse the same event key so the retry cannot replace its actor or target.
        tracing::warn!(event_key = event.key, error = %first_error, "retrying Discord audit staging");
        match stage_once(pool, &event, None).await {
            Ok(()) => return Ok(StageOutcome::Staged),
            Err(retry_error) => retry_error,
        }
    };
    tracing::warn!(
        event_key = event.key,
        error = %final_error,
        "spilling Discord audit event to durable local spool"
    );
    let record = make_spooled_event(&event);
    match spool_append_record(pool, &record).await {
        Ok(()) => Ok(StageOutcome::Spooled),
        Err(io_error) => {
            let db_hash = spool_db_hash(pool);
            let mut map = MEMORY_FALLBACK.lock().await;
            let bucket = map.entry(db_hash).or_default();
            if bucket.len() >= MAX_MEMORY_FALLBACK_PER_DB {
                return Err(format!(
                    "pg={final_error}; spool={io_error}; memory_fallback=full"
                ));
            }
            tracing::warn!(
                event_key = event.key,
                error = %io_error,
                "local audit spool unavailable; retaining event in memory for recovery"
            );
            bucket.push(record);
            Ok(StageOutcome::Spooled)
        }
    }
}

struct StageRow<'a> {
    key: &'a str,
    entity_type: &'a str,
    entity_id: &'a str,
    action: &'a str,
    actor: &'a str,
    detail: &'a Value,
    recorded_at: Option<DateTime<Utc>>,
}

const STAGE_ROW_SQL: &str = "INSERT INTO discord_audit_pending (event_key, entity_type, entity_id, action, actor, detail, recorded_at)
 VALUES ($1, $2, $3, $4, $5, $6, COALESCE($7, now()))
 ON CONFLICT (event_key) DO UPDATE SET
     entity_type = CASE
         WHEN discord_audit_pending.entity_type = 'session' AND EXCLUDED.entity_type <> 'session'
         THEN discord_audit_pending.entity_type
         ELSE EXCLUDED.entity_type
     END,
     entity_id = CASE
         WHEN discord_audit_pending.entity_type = 'session' AND EXCLUDED.entity_type <> 'session'
         THEN discord_audit_pending.entity_id
         ELSE EXCLUDED.entity_id
     END,
     detail = EXCLUDED.detail
 WHERE discord_audit_pending.action = 'reset'
   AND COALESCE(discord_audit_pending.detail->>'outcome', '') <> 'cleared'
   AND (
       COALESCE(EXCLUDED.detail->>'outcome', '') = 'cleared'
       OR discord_audit_pending.entity_type <> 'session'
       OR EXCLUDED.entity_type = 'session'
   )";

async fn stage_once(
    pool: &PgPool,
    event: &Event<'_>,
    recorded_at: Option<DateTime<Utc>>,
) -> Result<(), sqlx::Error> {
    stage_row(
        pool,
        &StageRow {
            key: event.key,
            entity_type: event.entity_type,
            entity_id: event.entity_id,
            action: event.action,
            actor: event.actor,
            detail: &event.detail,
            recorded_at,
        },
    )
    .await
}

async fn stage_owned(pool: &PgPool, entry: &SpooledEvent) -> Result<(), sqlx::Error> {
    stage_row(
        pool,
        &StageRow {
            key: &entry.key,
            entity_type: &entry.entity_type,
            entity_id: &entry.entity_id,
            action: &entry.action,
            actor: &entry.actor,
            detail: &entry.detail,
            recorded_at: Some(entry.recorded_at),
        },
    )
    .await
}

async fn stage_row(pool: &PgPool, row: &StageRow<'_>) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '1s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query(STAGE_ROW_SQL)
        .bind(row.key)
        .bind(row.entity_type)
        .bind(row.entity_id)
        .bind(row.action)
        .bind(row.actor)
        .bind(row.detail)
        .bind(row.recorded_at)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// One bounded batch. Removing pending rows and publishing them is one transaction.
pub async fn publish_pending(pool: &PgPool, key: Option<&str>) -> Result<(), sqlx::Error> {
    let blocked_keys = drain_spool(pool, key).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '1s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "WITH selected AS (
             SELECT event_key FROM discord_audit_pending
             WHERE ($1::text IS NULL OR event_key = $1)
               AND NOT (event_key = ANY($2))
             ORDER BY recorded_at, event_key LIMIT 100 FOR UPDATE SKIP LOCKED
         ), pending AS (
             DELETE FROM discord_audit_pending p USING selected s
             WHERE p.event_key = s.event_key RETURNING p.*
         )
         INSERT INTO audit_logs (discord_event_key, entity_type, entity_id, action, actor, detail, timestamp)
         SELECT event_key, entity_type, entity_id, action, actor, detail, recorded_at
         FROM pending ORDER BY recorded_at, event_key
         ON CONFLICT (discord_event_key) DO UPDATE SET
             entity_type = CASE
                 WHEN audit_logs.entity_type = 'session' AND EXCLUDED.entity_type <> 'session'
                 THEN audit_logs.entity_type
                 ELSE EXCLUDED.entity_type
             END,
             entity_id = CASE
                 WHEN audit_logs.entity_type = 'session' AND EXCLUDED.entity_type <> 'session'
                 THEN audit_logs.entity_id
                 ELSE EXCLUDED.entity_id
             END,
             detail = EXCLUDED.detail
         WHERE audit_logs.action = 'reset'
           AND COALESCE(audit_logs.detail->>'outcome', '') <> 'cleared'
           AND (
               COALESCE(EXCLUDED.detail->>'outcome', '') = 'cleared'
               OR audit_logs.entity_type <> 'session'
               OR EXCLUDED.entity_type = 'session'
           )",
    )
    .bind(key)
    .bind(&blocked_keys)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

fn spool_db_hash(pool: &PgPool) -> u64 {
    let options = pool.connect_options();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [
        options.get_host().as_bytes(),
        &options.get_port().to_le_bytes(),
        options.get_database().unwrap_or_default().as_bytes(),
    ] {
        for &byte in part {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn spool_paths(pool: &PgPool) -> io::Result<(PathBuf, PathBuf)> {
    let root = crate::config::runtime_root()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "runtime root unavailable"))?;
    let hash = spool_db_hash(pool);
    let dir = root.join("runtime").join("discord_audit_spool");
    Ok((
        dir.join(format!("{hash:016x}.jsonl")),
        dir.join(format!("{hash:016x}.lock")),
    ))
}

fn make_spooled_event(event: &Event<'_>) -> SpooledEvent {
    SpooledEvent {
        spool_id: uuid::Uuid::new_v4().to_string(),
        key: event.key.to_owned(),
        entity_type: event.entity_type.to_owned(),
        entity_id: event.entity_id.to_owned(),
        action: event.action.to_owned(),
        actor: event.actor.to_owned(),
        detail: event.detail.clone(),
        recorded_at: Utc::now(),
    }
}

async fn spool_append_record(pool: &PgPool, record: &SpooledEvent) -> io::Result<()> {
    let (data_path, lock_path) = spool_paths(pool)?;
    let line = serde_json::to_string(record).map_err(io::Error::other)?;
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        if let Some(parent) = data_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock = OpenOptions::new()
            .create(true)
            .write(true)
            .open(&lock_path)?;
        lock.lock()?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&data_path)?;
        // Leading newline isolates this record if a prior crash left a truncated line.
        writeln!(file, "\n{line}")?;
        file.sync_all()?;
        crate::domain::file_sync::fsync_parent_dir(&data_path)?;
        Ok(())
    })
    .await
    .map_err(io::Error::other)?
}

async fn drain_memory_fallback(
    pool: &PgPool,
    key: Option<&str>,
    blocked_keys: &mut Vec<String>,
) -> Result<(), sqlx::Error> {
    let db_hash = spool_db_hash(pool);
    let pending = {
        let mut map = MEMORY_FALLBACK.lock().await;
        let Some(bucket) = map.get_mut(&db_hash) else {
            return Ok(());
        };
        let mut selected = Vec::new();
        let mut kept = Vec::new();
        for entry in bucket.drain(..) {
            if key.is_some_and(|wanted| wanted != entry.key) {
                kept.push(entry);
            } else {
                selected.push(entry);
            }
        }
        if kept.is_empty() {
            map.remove(&db_hash);
        } else {
            *bucket = kept;
        }
        selected
    };
    if pending.is_empty() {
        return Ok(());
    }

    let mut remaining = Vec::new();
    let mut lock_timeout = None;
    let mut iter = pending.into_iter();
    while let Some(entry) = iter.next() {
        match stage_owned(pool, &entry).await {
            Ok(()) => {}
            Err(error) => {
                let timed_out = is_lock_timeout(&error);
                tracing::warn!(
                    event_key = entry.key,
                    %error,
                    "deferred in-memory Discord audit entry still blocked"
                );
                if spool_append_record(pool, &entry).await.is_err() {
                    remaining.push(entry.clone());
                }
                if !blocked_keys.contains(&entry.key) {
                    blocked_keys.push(entry.key);
                }
                if timed_out {
                    remaining.extend(iter);
                    lock_timeout = Some(error);
                    break;
                }
            }
        }
    }
    if !remaining.is_empty() {
        let mut map = MEMORY_FALLBACK.lock().await;
        let bucket = map.entry(db_hash).or_default();
        remaining.extend(bucket.drain(..));
        *bucket = remaining;
    }
    if let Some(error) = lock_timeout {
        return Err(error);
    }
    Ok(())
}

async fn drain_spool(pool: &PgPool, key: Option<&str>) -> Result<Vec<String>, sqlx::Error> {
    let mut blocked_keys = Vec::new();
    drain_memory_fallback(pool, key, &mut blocked_keys).await?;
    let Ok((data_path, lock_path)) = spool_paths(pool) else {
        return Ok(blocked_keys);
    };
    let read_data = data_path.clone();
    let read_lock = lock_path.clone();
    let entries = match tokio::task::spawn_blocking(move || -> io::Result<Vec<SpooledEvent>> {
        if !read_data.exists() {
            return Ok(Vec::new());
        }
        let lock = OpenOptions::new()
            .create(true)
            .write(true)
            .open(&read_lock)?;
        lock.lock()?;
        let content = fs::read_to_string(&read_data)?;
        Ok(content
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str::<SpooledEvent>(line).ok())
            .collect())
    })
    .await
    {
        Ok(Ok(entries)) if !entries.is_empty() => entries,
        _ => return Ok(blocked_keys),
    };

    let mut flushed_ids = HashSet::new();
    let mut lock_timeout = None;
    for entry in entries {
        if key.is_some_and(|wanted| wanted != entry.key) {
            continue;
        }
        match stage_owned(pool, &entry).await {
            Ok(()) => {
                flushed_ids.insert(entry.spool_id);
            }
            Err(error) => {
                let timed_out = is_lock_timeout(&error);
                tracing::warn!(
                    event_key = entry.key,
                    %error,
                    "deferred Discord audit spool entry still blocked"
                );
                if timed_out {
                    lock_timeout = Some(error);
                    break;
                }
                if !blocked_keys.contains(&entry.key) {
                    blocked_keys.push(entry.key);
                }
            }
        }
    }

    if !flushed_ids.is_empty() {
        let _ = tokio::task::spawn_blocking(move || -> io::Result<()> {
            let lock = OpenOptions::new()
                .create(true)
                .write(true)
                .open(&lock_path)?;
            lock.lock()?;
            let content = fs::read_to_string(&data_path).unwrap_or_default();
            let mut remaining = String::new();
            for line in content.lines().filter(|line| !line.trim().is_empty()) {
                let keep_line = serde_json::from_str::<SpooledEvent>(line)
                    .is_ok_and(|entry| !flushed_ids.contains(&entry.spool_id));
                if keep_line {
                    remaining.push_str(line);
                    remaining.push('\n');
                }
            }
            let tmp_path = data_path.with_extension("jsonl.tmp");
            let mut tmp = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)?;
            tmp.write_all(remaining.as_bytes())?;
            tmp.sync_all()?;
            drop(tmp);
            fs::rename(&tmp_path, &data_path)?;
            crate::domain::file_sync::fsync_parent_dir(&data_path)?;
            Ok(())
        })
        .await;
    }

    if let Some(error) = lock_timeout {
        return Err(error);
    }

    Ok(blocked_keys)
}
