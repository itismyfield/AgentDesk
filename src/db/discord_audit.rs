//! Durable custody of Discord audit metadata while the audit sink is unavailable.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;

const STAGE_BEGIN_TIMEOUT: Duration = Duration::from_millis(1000);
const SPOOL_LOCK_TIMEOUT: Duration = Duration::from_millis(300);

static FALLBACK_SEQ: AtomicU64 = AtomicU64::new(0);
static ACTIVE_INTENTS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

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

pub struct PrePostIntent {
    intent_id: String,
    path: PathBuf,
    drained_path: PathBuf,
}

impl Drop for PrePostIntent {
    fn drop(&mut self) {
        release_active_intent(&self.intent_id);
    }
}

impl PrePostIntent {
    pub async fn retire(self) -> io::Result<()> {
        let path = self.path.clone();
        let drained_path = self.drained_path.clone();
        tokio::task::spawn_blocking(move || retire_spool_file(&path, &drained_path))
            .await
            .map_err(io::Error::other)?
    }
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

fn register_active_intent(intent_id: &str) {
    ACTIVE_INTENTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(intent_id.to_owned());
}

fn release_active_intent(intent_id: &str) {
    ACTIVE_INTENTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(intent_id);
}

fn is_intent_active(intent_id: &str) -> bool {
    ACTIVE_INTENTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(intent_id)
}

fn is_lock_timeout(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|db_error| db_error.code())
        .as_deref()
        == Some("55P03")
}

fn should_spill_without_retry(error: &sqlx::Error) -> bool {
    is_lock_timeout(error) || matches!(error, sqlx::Error::PoolTimedOut)
}

/// Persists a pre-post intent in the local spool while keeping it hidden from
/// background recovery until the live send finishes or the process exits.
pub async fn record_intent(pool: &PgPool, event: Event<'_>) -> io::Result<PrePostIntent> {
    let layout = spool_layout(pool)?;
    let record = make_spooled_event(&event);
    let intent_id = record.spool_id.clone();
    let line = serde_json::to_string(&record).map_err(io::Error::other)?;
    register_active_intent(&intent_id);
    let dir = layout.dir.clone();
    let stem = format!("{:016x}.intent.{intent_id}", layout.hash);
    let write_result =
        tokio::task::spawn_blocking(move || write_atomic_spool_file(&dir, &stem, &line))
            .await
            .map_err(io::Error::other)
            .and_then(|res| res);
    match write_result {
        Ok(path) => Ok(PrePostIntent {
            intent_id,
            path,
            drained_path: layout.drained_path,
        }),
        Err(error) => {
            release_active_intent(&intent_id);
            Err(error)
        }
    }
}

/// Writes directly to `audit_logs`, spilling to the durable local spool on failure.
pub async fn stage(pool: &PgPool, event: Event<'_>) -> Result<StageOutcome, String> {
    let first_error = match stage_once(pool, &event, None).await {
        Ok(()) => return Ok(StageOutcome::Staged),
        Err(error) => error,
    };
    let final_error = if should_spill_without_retry(&first_error) {
        first_error
    } else {
        // The first statement may have committed before the connection failed.
        // Reuse the same event key so the retry cannot replace its actor or target.
        tracing::warn!(event_key = event.key, error = %first_error, "retrying Discord audit write");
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
    spool_append_record(pool, &record)
        .await
        .map(|()| StageOutcome::Spooled)
        .map_err(|io_error| format!("pg={final_error}; spool={io_error}"))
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

const STAGE_ROW_SQL: &str = "INSERT INTO audit_logs (discord_event_key, entity_type, entity_id, action, actor, detail, timestamp)
 VALUES ($1, $2, $3, $4, $5, $6, COALESCE($7, now()))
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
 WHERE (
     audit_logs.action = 'reset'
     AND COALESCE(audit_logs.detail->>'outcome', '') <> 'cleared'
     AND (
         COALESCE(EXCLUDED.detail->>'outcome', '') = 'cleared'
         OR audit_logs.entity_type <> 'session'
         OR EXCLUDED.entity_type = 'session'
     )
 ) OR (
     audit_logs.action = 'inject'
     AND COALESCE(audit_logs.detail->>'outcome', '') = 'post_attempted'
     AND COALESCE(EXCLUDED.detail->>'outcome', '') = 'discord_posted'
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
    let mut tx = tokio::time::timeout(STAGE_BEGIN_TIMEOUT, pool.begin())
        .await
        .map_err(|_| sqlx::Error::PoolTimedOut)??;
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

/// Replays locally spooled Discord audit events and orphaned pre-post intents into `audit_logs`.
pub async fn publish_pending(pool: &PgPool, key: Option<&str>) -> Result<(), sqlx::Error> {
    drain_spool(pool, key).await
}

fn spool_db_hash(pool: &PgPool) -> u64 {
    // Key spool files by database name so host alias or IP changes still recover the same spool.
    let options = pool.connect_options();
    let db_name = options.get_database().unwrap_or_default();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in db_name.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

struct SpoolLayout {
    dir: PathBuf,
    hash: u64,
    data_path: PathBuf,
    lock_path: PathBuf,
    drained_path: PathBuf,
}

fn spool_layout(pool: &PgPool) -> io::Result<SpoolLayout> {
    let root = crate::config::runtime_root()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "runtime root unavailable"))?;
    let hash = spool_db_hash(pool);
    let dir = root.join("runtime").join("discord_audit_spool");
    Ok(SpoolLayout {
        data_path: dir.join(format!("{hash:016x}.jsonl")),
        lock_path: dir.join(format!("{hash:016x}.lock")),
        drained_path: dir.join(format!("{hash:016x}.drained")),
        dir,
        hash,
    })
}

fn try_lock_bounded(file: &fs::File, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "timed out waiting for Discord audit spool lock",
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

fn append_primary_spool(layout: &SpoolLayout, line: &str) -> io::Result<()> {
    fs::create_dir_all(&layout.dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&layout.lock_path)?;
    try_lock_bounded(&lock, SPOOL_LOCK_TIMEOUT)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&layout.data_path)?;
    // Leading newline isolates this record if a prior crash left a truncated line.
    writeln!(file, "\n{line}")?;
    file.sync_all()?;
    crate::domain::file_sync::fsync_parent_dir(&layout.data_path)?;
    Ok(())
}

fn write_atomic_spool_file(dir: &Path, stem: &str, line: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let tmp_path = dir.join(format!("{stem}.tmp"));
    let final_path = dir.join(format!("{stem}.jsonl"));
    let mut tmp = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp_path)?;
    writeln!(tmp, "{line}")?;
    tmp.sync_all()?;
    drop(tmp);
    fs::rename(&tmp_path, &final_path)?;
    crate::domain::file_sync::fsync_parent_dir(&final_path)?;
    Ok(final_path)
}

fn append_atomic_fallback(dir: &Path, hash: u64, line: &str) -> io::Result<()> {
    let ts_ms = Utc::now().timestamp_millis().max(0) as u64;
    let seq = FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nonce = uuid::Uuid::new_v4().simple();
    let stem = format!("{hash:016x}.fallback.{ts_ms:020}.{seq:08}.{pid}.{nonce}");
    write_atomic_spool_file(dir, &stem, line)?;
    Ok(())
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
    let layout = spool_layout(pool)?;
    let line = serde_json::to_string(record).map_err(io::Error::other)?;
    let key = record.key.clone();
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        match append_primary_spool(&layout, &line) {
            Ok(()) => Ok(()),
            Err(primary_error) => {
                // Fall back to a lock-free atomic file when the primary file or lock is blocked.
                tracing::warn!(
                    event_key = key,
                    error = %primary_error,
                    "primary Discord audit spool unavailable; writing atomic fallback file"
                );
                append_atomic_fallback(&layout.dir, layout.hash, &line).map_err(|fallback_error| {
                    io::Error::other(format!(
                        "primary={primary_error}; fallback={fallback_error}"
                    ))
                })
            }
        }
    })
    .await
    .map_err(io::Error::other)?
}

fn list_prefixed_jsonl_files(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(prefix) && name.ends_with(".jsonl"))
        })
        .collect();
    files.sort();
    files
}

fn parse_spooled_lines(content: &[u8]) -> Vec<SpooledEvent> {
    let mut entries = Vec::new();
    for raw_line in content.split(|&byte| byte == b'\n') {
        let line = raw_line.trim_ascii();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<SpooledEvent>(line) {
            Ok(entry) => entries.push(entry),
            Err(error) => {
                tracing::warn!(
                    %error,
                    bytes = line.len(),
                    "skipping corrupt Discord audit spool line"
                );
            }
        }
    }
    entries
}

fn retire_spool_file(path: &Path, drained_path: &Path) -> io::Result<()> {
    match fs::rename(path, drained_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    if let Ok(file) = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(drained_path)
    {
        let _ = file.sync_all();
    }
    crate::domain::file_sync::fsync_parent_dir(drained_path)?;
    Ok(())
}

async fn drain_primary_spool(
    pool: &PgPool,
    layout: &SpoolLayout,
    key: Option<&str>,
) -> Result<(), sqlx::Error> {
    let read_data = layout.data_path.clone();
    let read_lock = layout.lock_path.clone();
    let entries = match tokio::task::spawn_blocking(move || -> io::Result<Vec<SpooledEvent>> {
        if !read_data.is_file() {
            return Ok(Vec::new());
        }
        let lock = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&read_lock)?;
        try_lock_bounded(&lock, SPOOL_LOCK_TIMEOUT)?;
        let content = fs::read(&read_data)?;
        Ok(parse_spooled_lines(&content))
    })
    .await
    {
        Ok(Ok(entries)) if !entries.is_empty() => entries,
        Ok(Err(error)) => {
            tracing::warn!(%error, "could not read primary Discord audit spool");
            return Ok(());
        }
        _ => return Ok(()),
    };

    let mut flushed_ids = HashSet::new();
    let mut timeout_error = None;
    for entry in entries {
        if key.is_some_and(|wanted| wanted != entry.key) {
            continue;
        }
        match stage_owned(pool, &entry).await {
            Ok(()) => {
                flushed_ids.insert(entry.spool_id);
            }
            Err(error) => {
                let timed_out = should_spill_without_retry(&error);
                tracing::warn!(
                    event_key = entry.key,
                    %error,
                    "deferred Discord audit spool entry still blocked"
                );
                if timed_out {
                    timeout_error = Some(error);
                    break;
                }
            }
        }
    }

    if !flushed_ids.is_empty() {
        let data_path = layout.data_path.clone();
        let lock_path = layout.lock_path.clone();
        let compacted = tokio::task::spawn_blocking(move || -> io::Result<()> {
            let lock = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&lock_path)?;
            try_lock_bounded(&lock, SPOOL_LOCK_TIMEOUT)?;
            // Abort compaction on any re-read error so unflushed records are never overwritten.
            let content = fs::read(&data_path)?;
            let mut remaining = Vec::new();
            for raw_line in content.split(|&byte| byte == b'\n') {
                let line = raw_line.trim_ascii();
                if line.is_empty() {
                    continue;
                }
                let keep_line = serde_json::from_slice::<SpooledEvent>(line)
                    .is_ok_and(|entry| !flushed_ids.contains(&entry.spool_id));
                if keep_line {
                    remaining.extend_from_slice(line);
                    remaining.push(b'\n');
                }
            }
            let tmp_path = data_path.with_extension("jsonl.tmp");
            let mut tmp = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)?;
            tmp.write_all(&remaining)?;
            tmp.sync_all()?;
            drop(tmp);
            fs::rename(&tmp_path, &data_path)?;
            crate::domain::file_sync::fsync_parent_dir(&data_path)?;
            Ok(())
        })
        .await;
        if let Ok(Err(error)) = compacted {
            tracing::warn!(
                %error,
                "could not compact Discord audit spool; preserving original spool file"
            );
        }
    }

    if let Some(error) = timeout_error {
        return Err(error);
    }
    Ok(())
}

async fn drain_atomic_files(
    pool: &PgPool,
    layout: &SpoolLayout,
    prefix: String,
    key: Option<&str>,
    skip_active_intents: bool,
) -> Result<(), sqlx::Error> {
    let dir = layout.dir.clone();
    let prefix_for_list = prefix.clone();
    let files =
        tokio::task::spawn_blocking(move || list_prefixed_jsonl_files(&dir, &prefix_for_list))
            .await
            .unwrap_or_default();
    for path in files {
        if skip_active_intents
            && let Some(intent_id) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(&prefix))
                .and_then(|name| name.strip_suffix(".jsonl"))
            && is_intent_active(intent_id)
        {
            continue;
        }
        let read_path = path.clone();
        let entries = match tokio::task::spawn_blocking(move || -> io::Result<Vec<SpooledEvent>> {
            let content = fs::read(&read_path)?;
            Ok(parse_spooled_lines(&content))
        })
        .await
        {
            Ok(Ok(entries)) => entries,
            Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => continue,
            Ok(Err(error)) => {
                tracing::warn!(path = %path.display(), %error, "could not read atomic Discord audit spool file");
                continue;
            }
            Err(_) => continue,
        };

        let has_entries = !entries.is_empty();
        let mut all_flushed = true;
        let mut timeout_error = None;
        for entry in entries {
            if key.is_some_and(|wanted| wanted != entry.key) {
                all_flushed = false;
                continue;
            }
            match stage_owned(pool, &entry).await {
                Ok(()) => {}
                Err(error) => {
                    all_flushed = false;
                    let timed_out = should_spill_without_retry(&error);
                    tracing::warn!(
                        event_key = entry.key,
                        %error,
                        "deferred atomic Discord audit entry still blocked"
                    );
                    if timed_out {
                        timeout_error = Some(error);
                        break;
                    }
                }
            }
        }
        if all_flushed && (key.is_none() || has_entries) {
            let retire_path = path.clone();
            let drained_path = layout.drained_path.clone();
            let retired =
                tokio::task::spawn_blocking(move || retire_spool_file(&retire_path, &drained_path))
                    .await;
            if let Ok(Err(error)) = retired {
                tracing::warn!(path = %path.display(), %error, "could not retire drained atomic audit file");
            }
        }
        if let Some(error) = timeout_error {
            return Err(error);
        }
    }
    Ok(())
}

async fn drain_spool(pool: &PgPool, key: Option<&str>) -> Result<(), sqlx::Error> {
    let Ok(layout) = spool_layout(pool) else {
        return Ok(());
    };
    drain_primary_spool(pool, &layout, key).await?;
    drain_atomic_files(
        pool,
        &layout,
        format!("{:016x}.fallback.", layout.hash),
        key,
        false,
    )
    .await?;
    drain_atomic_files(
        pool,
        &layout,
        format!("{:016x}.intent.", layout.hash),
        key,
        true,
    )
    .await?;
    Ok(())
}
