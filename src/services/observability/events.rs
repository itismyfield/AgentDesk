//! Bounded in-memory structured event log with periodic JSONL flush.
//!
//! Introduced by #1070. Complements the heavier SQL-backed event path already
//! in `observability::mod` by providing a lock-light ring buffer suitable for
//! very cheap hot-path writes and in-process inspection via `recent`.
//!
//! The buffer is bounded (`MAX_EVENTS`) — the oldest event is dropped when full.
//! A background task (spawned by `ensure_flusher`) flushes new events to
//! `~/.adk/release/logs/observability-events.jsonl` every 60 seconds.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[cfg(test)]
mod capture_tests;
#[cfg(test)]
mod overflow_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod test_capture;

use serde::Serialize;
use serde_json::Value;

/// Capacity of the in-memory ring buffer (per issue spec: last N=10000).
pub const MAX_EVENTS: usize = 10_000;
/// Background flush interval.
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(60);
const MAX_EVENT_LOG_BYTES: u64 = 64 * 1024 * 1024;

/// Structured event record. Callers provide a free-form JSON `payload`; the
/// infrastructure timestamps with milliseconds since the Unix epoch.
#[derive(Debug, Clone, Serialize)]
pub struct StructuredEvent {
    pub event_type: String,
    pub channel_id: Option<u64>,
    pub provider: Option<String>,
    pub timestamp_ms: i64,
    pub payload: Value,
}

impl StructuredEvent {
    pub fn new(
        event_type: impl Into<String>,
        channel_id: Option<u64>,
        provider: Option<&str>,
        payload: Value,
    ) -> Self {
        Self {
            event_type: event_type.into(),
            channel_id,
            provider: provider.map(|p| p.trim().to_ascii_lowercase()),
            timestamp_ms: now_millis(),
            payload,
        }
    }
}

fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Keep history, absolute indices, and overflow state under one mutex so a
/// snapshot cannot skip a concurrently pushed event.
#[derive(Debug, Default)]
struct EventLogInner {
    buffer: VecDeque<StructuredEvent>,
    next_logical_idx: u64,
    last_flushed_idx: u64,
    /// Events evicted before persistence was acknowledged, excluding history
    /// already saved to disk.
    dropped_total: u64,
    loss_warned: bool,
}

/// Bounded ring buffer for structured events.
#[derive(Debug)]
pub struct EventLog {
    capacity: usize,
    inner: Mutex<EventLogInner>,
}

impl EventLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            inner: Mutex::new(EventLogInner {
                buffer: VecDeque::with_capacity(capacity.max(1)),
                ..EventLogInner::default()
            }),
        }
    }

    pub fn push(&self, event: StructuredEvent) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if inner.buffer.len() == self.capacity {
            let oldest_idx = inner
                .next_logical_idx
                .saturating_sub(inner.buffer.len() as u64);
            let unflushed = oldest_idx >= inner.last_flushed_idx;
            inner.buffer.pop_front();
            if unflushed {
                inner.dropped_total = inner.dropped_total.saturating_add(1);
                let already_warned = std::mem::replace(&mut inner.loss_warned, true);
                if already_warned {
                    tracing::debug!(
                        capacity = self.capacity,
                        total_dropped = inner.dropped_total,
                        "[observability] event ring buffer full; dropping unflushed event"
                    );
                } else {
                    tracing::warn!(
                        capacity = self.capacity,
                        total_dropped = inner.dropped_total,
                        "[observability] event ring buffer full; dropping unflushed event"
                    );
                }
            } else {
                inner.loss_warned = false;
                tracing::debug!(
                    capacity = self.capacity,
                    "[observability] evicting flushed event from recent history"
                );
            }
        }
        inner.buffer.push_back(event);
        #[cfg(any(test, feature = "test-support"))]
        if GLOBAL_EVENT_LOG
            .get()
            .is_some_and(|global| std::ptr::eq(global.as_ref(), self))
        {
            if let Some(event) = inner.buffer.back() {
                test_capture::record(event);
            }
        }
        inner.next_logical_idx = inner.next_logical_idx.saturating_add(1);
    }

    /// Return up to `limit` most recent events (newest last).
    pub fn recent(&self, limit: usize) -> Vec<StructuredEvent> {
        let Ok(inner) = self.inner.lock() else {
            return Vec::new();
        };
        let len = inner.buffer.len();
        let take = limit.min(len);
        inner.buffer.iter().skip(len - take).cloned().collect()
    }

    /// Snapshot events not yet persisted. Commit the returned watermark only
    /// after successful persistence; snapshots alone do not advance the cursor.
    pub fn drain_unflushed(&self) -> (Vec<StructuredEvent>, u64) {
        let Ok(inner) = self.inner.lock() else {
            return (Vec::new(), 0);
        };

        // Buffer holds at most `capacity` most recent events. The absolute
        // index of `buf.front()` is `next_logical_idx - buffer.len()`.
        let next_idx = inner.next_logical_idx;
        let buf_start_abs = next_idx.saturating_sub(inner.buffer.len() as u64);
        let begin_abs = inner.last_flushed_idx.max(buf_start_abs);
        if begin_abs >= next_idx {
            return (Vec::new(), next_idx);
        }
        let skip = (begin_abs - buf_start_abs) as usize;
        let events: Vec<StructuredEvent> = inner.buffer.iter().skip(skip).cloned().collect();
        (events, next_idx)
    }

    pub fn commit_flushed(&self, new_idx: u64) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if new_idx > inner.last_flushed_idx {
            inner.last_flushed_idx = new_idx;
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.buffer.clear();
            inner.next_logical_idx = 0;
            inner.last_flushed_idx = 0;
            inner.dropped_total = 0;
            inner.loss_warned = false;
        }
    }
}

pub static GLOBAL_EVENT_LOG: OnceLock<Arc<EventLog>> = OnceLock::new();
static FLUSHER_STARTED: OnceLock<()> = OnceLock::new();

// Test seams for the capture stress tests mounted in the services test host.
#[cfg(any(test, feature = "test-support"))]
pub fn install_global_for_test(log: Arc<EventLog>) -> Result<(), Arc<EventLog>> {
    GLOBAL_EVENT_LOG.set(log)
}

#[cfg(any(test, feature = "test-support"))]
impl EventLog {
    /// Holds the buffer lock (poisoned or not), so a panic while held poisons it as a failed append would.
    pub fn hold_lock_for_test(&self) -> impl Sized + '_ {
        self.inner.lock()
    }
}

pub fn global() -> Arc<EventLog> {
    GLOBAL_EVENT_LOG
        .get_or_init(|| Arc::new(EventLog::new(MAX_EVENTS)))
        .clone()
}

pub fn record(event: StructuredEvent) {
    global().push(event);
}

pub(super) fn record_emitted(
    event_type: &str,
    channel_id: Option<u64>,
    provider: Option<&str>,
    payload: Value,
) {
    record(StructuredEvent::new(
        event_type, channel_id, provider, payload,
    ));
}

pub fn record_simple(
    event_type: &str,
    channel_id: Option<u64>,
    provider: Option<&str>,
    payload: Value,
) {
    global().push(StructuredEvent::new(
        event_type.to_string(),
        channel_id,
        provider,
        payload,
    ));
}

pub fn recent(limit: usize) -> Vec<StructuredEvent> {
    global().recent(limit)
}

/// Flush target path. Honors `ADK_OBSERVABILITY_EVENTS_PATH` for tests.
pub fn flush_target_path() -> PathBuf {
    if let Ok(override_path) = std::env::var("ADK_OBSERVABILITY_EVENTS_PATH") {
        if !override_path.trim().is_empty() {
            return PathBuf::from(override_path);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".adk")
        .join("release")
        .join("logs")
        .join("observability-events.jsonl")
}

/// Append the given events to the JSONL target. Returns `Ok(())` on success.
pub fn flush_events_to_disk(events: &[StructuredEvent]) -> std::io::Result<()> {
    append_bounded_events(&flush_target_path(), events, MAX_EVENT_LOG_BYTES)
}

fn append_bounded_events(path: &Path, events: &[StructuredEvent], limit: u64) -> io::Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_added_extension("lock"))?;
    lock.try_lock().map_err(io::Error::from)?;
    let previous = path.with_added_extension("1");
    let mut file = open_event_log(path)?;
    let mut len = file.metadata()?.len();
    for ev in events {
        let mut line = serde_json::to_vec(ev)
            .unwrap_or_else(|_| b"{\"event_type\":\"_serialize_error\"}".to_vec());
        line.push(b'\n');
        if line.len() as u64 > limit {
            tracing::warn!(
                bytes = line.len(),
                limit,
                "observability event exceeds JSONL limit; saving omission marker"
            );
            line = serde_json::to_vec(&StructuredEvent {
                event_type: "_oversized_event".to_owned(),
                channel_id: ev.channel_id,
                provider: None,
                timestamp_ms: ev.timestamp_ms,
                payload: Value::Null,
            })
            .map_err(io::Error::other)?;
            line.push(b'\n');
        }
        let line_bytes = line.len() as u64;
        if line_bytes > limit {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if line_bytes > limit.saturating_sub(len) {
            drop(file);
            fs::rename(path, &previous)?;
            file = open_event_log(path)?;
            len = 0;
        }
        file.write_all(&line)?;
        len += line_bytes;
    }
    Ok(())
}

fn open_event_log(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// #2049 Finding 1: Dead-letter JSONL dump for event batches that failed to
/// flush to PostgreSQL. Output lives in the same logs directory as
/// `flush_target_path()`, with the file name
/// `observability-<suffix>-dlq.jsonl` so operators can grep by event family.
/// Callers pass arbitrary serializable rows so this helper can be reused for
/// both `observability_events` and `agent_quality_event` batches.
pub fn flush_dead_letter_jsonl<T: serde::Serialize>(
    suffix: &str,
    rows: &[T],
) -> std::io::Result<()> {
    use std::fs::{OpenOptions, create_dir_all};
    use std::io::Write;
    if rows.is_empty() {
        return Ok(());
    }
    let base = flush_target_path();
    let parent = base.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home)
            .join(".adk")
            .join("release")
            .join("logs")
    });
    let _ = create_dir_all(&parent);
    let file_name = format!("observability-{suffix}-dlq.jsonl");
    let path = parent.join(file_name);
    let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
    for row in rows {
        let line = serde_json::to_string(row)
            .unwrap_or_else(|_| "{\"_serialize_error\":true}".to_string());
        f.write_all(line.as_bytes())?;
        f.write_all(b"\n")?;
    }
    Ok(())
}

/// Spawn the background flush task (idempotent).
pub fn ensure_flusher() {
    if FLUSHER_STARTED.set(()).is_err() {
        return;
    }
    let log = global();
    // If there's no runtime yet, try_spawn. If we're outside tokio context,
    // silently skip — tests or short-lived tools don't require flushing.
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let mut ticker = tokio::time::interval(FLUSH_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip the first immediate tick.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let (events, new_idx) = log.drain_unflushed();
                if events.is_empty() {
                    continue;
                }
                if let Err(error) = flush_events_to_disk(&events) {
                    tracing::warn!(%error, "observability events flush failed");
                } else {
                    log.commit_flushed(new_idx);
                }
            }
        });
    }
}
