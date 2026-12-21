//! Durable custody of Discord audit metadata while the audit sink is unavailable.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Acquire, PgPool};

const STAGE_TIMEOUT: Duration = Duration::from_secs(1);

static FALLBACK_SEQ: AtomicU64 = AtomicU64::new(0);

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
    file: fs::File,
    path: PathBuf,
    drained_path: PathBuf,
}

impl PrePostIntent {
    pub async fn retire(self) -> io::Result<()> {
        tokio::task::spawn_blocking(move || {
            retire_spool_file(&self.file, &self.path, &self.drained_path)
        })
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

fn should_spill_without_retry(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::PoolTimedOut => true,
        sqlx::Error::Io(error) => error.kind() == io::ErrorKind::TimedOut,
        sqlx::Error::Database(error) => matches!(error.code().as_deref(), Some("55P03" | "57014")),
        _ => false,
    }
}

/// Persists a pre-post intent in the local spool while keeping it hidden from
/// background recovery until the live send finishes or the process exits.
pub async fn record_intent(pool: &PgPool, event: Event<'_>) -> io::Result<PrePostIntent> {
    let layout = spool_layout(pool)?;
    let record = make_spooled_event(&event);
    let line = serde_json::to_string(&record).map_err(io::Error::other)?;
    let dir = layout.dir;
    let stem = format!("{:016x}.intent.{}", layout.hash, record.spool_id);
    let (path, file) =
        tokio::task::spawn_blocking(move || write_atomic_spool_file(&dir, &stem, &line))
            .await
            .map_err(io::Error::other)??;
    Ok(PrePostIntent {
        file,
        path,
        drained_path: layout.drained_path,
    })
}

/// Writes directly to `audit_logs`, spilling to the durable local spool on failure.
pub async fn stage(pool: &PgPool, event: Event<'_>) -> Result<StageOutcome, String> {
    let record = make_spooled_event(&event);
    let first_error = match stage_row(pool, &record, None).await {
        Ok(()) => return Ok(StageOutcome::Staged),
        Err(error) => error,
    };
    let final_error = if should_spill_without_retry(&first_error) {
        first_error
    } else {
        // The first statement may have committed before the connection failed.
        // Reuse the same event key so the retry cannot replace its actor or target.
        tracing::warn!(event_key = event.key, error = %first_error, "retrying Discord audit write");
        match stage_row(pool, &record, None).await {
            Ok(()) => return Ok(StageOutcome::Staged),
            Err(retry_error) => retry_error,
        }
    };
    tracing::warn!(
        event_key = event.key,
        error = %final_error,
        "spilling Discord audit event to durable local spool"
    );
    spool_event(pool, &record)
        .await
        .map(|()| StageOutcome::Spooled)
        .map_err(|io_error| format!("pg={final_error}; spool={io_error}"))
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

async fn stage_row(
    pool: &PgPool,
    row: &SpooledEvent,
    recorded_at: Option<DateTime<Utc>>,
) -> Result<(), sqlx::Error> {
    let mut connection = None;
    let write = async {
        let mut tx = connection.insert(pool.acquire().await?).begin().await?;
        sqlx::query("SET LOCAL lock_timeout = '1s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout = '1s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query(STAGE_ROW_SQL)
            .bind(&row.key)
            .bind(&row.entity_type)
            .bind(&row.entity_id)
            .bind(&row.action)
            .bind(&row.actor)
            .bind(&row.detail)
            .bind(recorded_at)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    };
    match tokio::time::timeout(STAGE_TIMEOUT, write).await {
        Ok(result) => result,
        Err(error) => {
            // A stalled response can leave unread messages on the connection.
            if let Some(mut connection) = connection {
                connection.close_on_drop();
            }
            Err(sqlx::Error::Io(error.into()))
        }
    }
}

/// Replays locally spooled Discord audit events and orphaned pre-post intents into `audit_logs`.
pub async fn publish_pending(pool: &PgPool, key: Option<&str>) -> Result<(), sqlx::Error> {
    let Ok(layout) = spool_layout(pool) else {
        return Ok(());
    };
    let detach = layout.clone();
    if let Ok(Err(error)) = tokio::task::spawn_blocking(move || detach_primary_spool(&detach)).await
    {
        tracing::warn!(%error, "could not detach primary Discord audit spool");
    }
    drain_atomic_files(
        pool,
        &layout,
        format!("{:016x}.fallback.", layout.hash),
        key,
    )
    .await?;
    drain_atomic_files(pool, &layout, format!("{:016x}.intent.", layout.hash), key).await
}

fn spool_db_hash(pool: &PgPool) -> u64 {
    // SQLx resolves the URL and PG defaults; PostgreSQL uses the login name if dbname is absent.
    let options = pool.connect_options();
    let db_name = options
        .get_database()
        .unwrap_or_else(|| options.get_username());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in db_name.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[derive(Clone)]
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

fn detach_primary_spool(layout: &SpoolLayout) -> io::Result<()> {
    if !layout.data_path.is_file() {
        return Ok(());
    }
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&layout.lock_path)?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(()),
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }
    let detached = layout.dir.join(format!(
        "{:016x}.fallback.{:020}.{}.jsonl",
        layout.hash,
        0,
        uuid::Uuid::new_v4().simple()
    ));
    fs::rename(&layout.data_path, &detached)?;
    crate::domain::file_sync::fsync_parent_dir(&detached)
}

fn write_atomic_spool_file(dir: &Path, stem: &str, line: &str) -> io::Result<(PathBuf, fs::File)> {
    fs::create_dir_all(dir)?;
    let tmp_path = dir.join(format!("{stem}.tmp"));
    let final_path = dir.join(format!("{stem}.jsonl"));
    let mut tmp = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&tmp_path)?;
    // Take ownership before the rename makes the file visible to a recovery worker.
    tmp.try_lock().map_err(io::Error::from)?;
    writeln!(tmp, "{line}")?;
    tmp.sync_all()?;
    fs::rename(&tmp_path, &final_path)?;
    if let Err(error) = crate::domain::file_sync::fsync_parent_dir(&final_path) {
        let _ = fs::remove_file(&final_path);
        return Err(error);
    }
    Ok((final_path, tmp))
}

async fn spool_event(pool: &PgPool, record: &SpooledEvent) -> io::Result<()> {
    let layout = spool_layout(pool)?;
    let line = serde_json::to_string(record).map_err(io::Error::other)?;
    let ts_ms = Utc::now().timestamp_millis().max(0) as u64;
    let seq = FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let nonce = uuid::Uuid::new_v4().simple();
    let stem = format!(
        "{:016x}.fallback.{ts_ms:020}.{seq:08}.{pid}.{nonce}",
        layout.hash
    );
    tokio::task::spawn_blocking(move || {
        write_atomic_spool_file(&layout.dir, &stem, &line).map(drop)
    })
    .await
    .map_err(io::Error::other)?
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

fn retire_spool_file(file: &fs::File, path: &Path, drained_path: &Path) -> io::Result<()> {
    match fs::rename(path, drained_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    if file.set_len(0).is_ok() {
        let _ = file.sync_all();
    }
    crate::domain::file_sync::fsync_parent_dir(drained_path)?;
    Ok(())
}

async fn drain_atomic_files(
    pool: &PgPool,
    layout: &SpoolLayout,
    prefix: String,
    key: Option<&str>,
) -> Result<(), sqlx::Error> {
    let dir = layout.dir.clone();
    let files = tokio::task::spawn_blocking(move || list_prefixed_jsonl_files(&dir, &prefix))
        .await
        .unwrap_or_default();
    for path in files {
        let read_path = path.clone();
        let (file, entries) = match tokio::task::spawn_blocking(move || {
            read_atomic_spool_file(&read_path)
        })
        .await
        {
            Ok(Ok(Some(claimed))) => claimed,
            Ok(Ok(None)) => continue,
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
            match stage_row(pool, &entry, Some(entry.recorded_at)).await {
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
            let retired = tokio::task::spawn_blocking(move || {
                retire_spool_file(&file, &retire_path, &drained_path)
            })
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

fn read_atomic_spool_file(path: &Path) -> io::Result<Option<(fs::File, Vec<SpooledEvent>)>> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }
    // The previous owner may have retired the path between open and lock.
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut content = Vec::new();
    file.read_to_end(&mut content)?;
    Ok(Some((file, parse_spooled_lines(&content))))
}
