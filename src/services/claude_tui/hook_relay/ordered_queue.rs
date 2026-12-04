use crate::services::process::reaping::CommandReapExt;
use crate::services::tui_prompt_dedupe::binding_context::HookBindingEnvelope;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::response_window::{budget_millis, may_publish, respond_by};
use super::{
    FAILURE_MARKER_WORKER_ENV, HookRelayFailureMarker, HookRelayFailureMarkerWriteRequest,
    NON_WAIT_RELAY_WORKER_ENV, failure_marker_dir, marker_component,
    relay_hook_event_response_with_request_timeout, relay_hook_event_with_request,
    write_hook_relay_failure_marker,
};
use crate::services::claude_tui::hook_server::relay_receipts::{DELIVERY_TTL, LEDGER_RETENTION};

#[path = "queue_retention.rs"]
mod queue_retention;
#[path = "recovery_pace.rs"]
mod recovery_pace;
#[cfg(all(test, unix))]
use crate::services::claude_tui::hook_server::relay_receipts::{
    RELAY_DEADLINE_HEADER, RELAY_PUBLISHED_AT_HEADER, RELAY_REQUEST_ID_HEADER,
};
use queue_retention::{IdleQueueRetentionGuard, prune_artifact_dir};

const RELAY_QUEUE_IDLE_GRACE: Duration = Duration::from_millis(250);
const RELAY_RESPONSE_POLL_INTERVAL: Duration = Duration::from_millis(5);
const RELAY_IN_FLIGHT_RETRY_INTERVAL: Duration = Duration::from_millis(25);
const RELAY_RECOVERY_REPROBE: Duration = Duration::from_millis(250);
const MAX_ACTIVE_QUEUE_FILES: usize = 4096;
const MAX_QUARANTINE_FILES: usize = 256;
const MAX_ORPHAN_RESPONSE_FILES: usize = 1024;

#[derive(Debug, Serialize, Deserialize)]
struct OrderedHookRelayRequest {
    request_id: String,
    published_at: DateTime<Utc>,
    delivery_deadline: DateTime<Utc>,
    endpoint: String,
    provider: String,
    event: String,
    session_id: String,
    payload: Value,
    #[serde(default)]
    binding: Option<HookBindingEnvelope>,
    marker_dir: PathBuf,
    response: Option<OrderedHookRelayResponseTarget>,
}

#[derive(Debug, Serialize, Deserialize)]
struct OrderedHookRelayResponseTarget {
    path: PathBuf,
    timeout_millis: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct OrderedHookRelayResponse {
    result: Result<Value, String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct OrderedHookRelayWorkerRequest {
    queue_dir: PathBuf,
}

#[derive(Debug, Serialize)]
struct OrderedHookRelayQuarantineEvidence {
    original_path: PathBuf,
    quarantined_path: PathBuf,
    error: String,
    recorded_at: DateTime<Utc>,
}

fn relay_queue_subdir(provider: &str) -> String {
    let provider = marker_component(&provider.trim().to_ascii_lowercase());
    format!("runtime/{provider}_tui_hook_relay_queue")
}

pub(super) fn relay_queue_dir(provider: &str, session_id: &str) -> Option<PathBuf> {
    let session_key = blake3::hash(session_id.as_bytes()).to_hex().to_string();
    crate::config::runtime_root()
        .map(|root| root.join(relay_queue_subdir(provider)).join(session_key))
}

struct RelayQueueFileLock {
    file: std::fs::File,
}

impl Drop for RelayQueueFileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

fn lock_relay_queue_file(
    path: &Path,
    nonblocking: bool,
) -> Result<Option<RelayQueueFileLock>, String> {
    lock_relay_queue_file_with_mode(path, nonblocking, true)
}

fn lock_relay_queue_file_with_mode(
    path: &Path,
    nonblocking: bool,
    exclusive: bool,
) -> Result<Option<RelayQueueFileLock>, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("create hook relay queue dir {}: {err}", parent.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|err| format!("open hook relay queue lock {}: {err}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let operation = if exclusive {
            libc::LOCK_EX
        } else {
            libc::LOCK_SH
        } | if nonblocking { libc::LOCK_NB } else { 0 };
        if unsafe { libc::flock(file.as_raw_fd(), operation) } != 0 {
            let error = std::io::Error::last_os_error();
            if nonblocking
                && matches!(
                    error.raw_os_error(),
                    Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
                )
            {
                return Ok(None);
            }
            return Err(format!("lock hook relay queue {}: {error}", path.display()));
        }
        Ok(Some(RelayQueueFileLock { file }))
    }
    #[cfg(not(unix))]
    {
        let _ = (file, nonblocking);
        Err("ordered hook relay queue locking is unsupported on this platform".to_string())
    }
}

fn publish_atomic_file(path: &Path, bytes: &[u8], label: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{label} path has no parent: {}", path.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|err| format!("create {label} dir {}: {err}", parent.display()))?;
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("relay");
    let temp_path = parent.join(format!(".{filename}.tmp.{}", uuid::Uuid::new_v4().simple()));
    use std::io::Write;
    let result = (|| {
        let mut temp = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|err| format!("create {label} temp: {err}"))?;
        #[cfg(test)]
        let mut temp = tests::SyncProbe(&mut temp, &temp_path);
        temp.write_all(bytes)
            .map_err(|err| format!("write {label} temp: {err}"))?;
        sync_atomic_stage(label, "temp", || temp.sync_all())?;
        std::fs::rename(&temp_path, path)
            .map_err(|err| format!("publish {label} {}: {err}", path.display()))?;
        sync_atomic_stage(label, "parent", || {
            crate::domain::file_sync::fsync_parent_dir(path)
        })
    })();
    if result.is_err() {
        // After rename only the temporary name may be cleaned up, never the destination.
        let _ = std::fs::remove_file(&temp_path);
    }
    result
}

fn sync_atomic_stage(
    label: &str,
    stage: &str,
    sync: impl FnOnce() -> std::io::Result<()>,
) -> Result<(), String> {
    #[cfg(test)]
    tests::atomic_sync_fault(label, stage)?;
    sync().map_err(|err| format!("sync {label} {stage}: {err}"))
}

fn queue_request_paths(queue_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut paths = std::fs::read_dir(queue_dir)
        .map_err(|err| format!("read hook relay queue {}: {err}", queue_dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".request.json"))
        })
        .collect::<Vec<_>>();
    paths.sort();
    Ok(paths)
}

fn queue_ingress_paths(queue_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let ingress_dir = queue_dir.join("ingress");
    let entries = match std::fs::read_dir(&ingress_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "read hook relay ingress {}: {error}",
                ingress_dir.display()
            ));
        }
    };
    let mut paths = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".ingress.json"))
        })
        .collect::<Vec<_>>();
    paths.sort();
    Ok(paths)
}

fn sequence_from_embedded_filename(path: &Path) -> Option<u64> {
    let name = path.file_name()?.to_str()?;
    name.as_bytes()
        .windows(21)
        .filter_map(|window| {
            (window[20] == b'-' && window[..20].iter().all(u8::is_ascii_digit))
                .then(|| std::str::from_utf8(&window[..20]).ok()?.parse::<u64>().ok())
                .flatten()
        })
        .max()
}

fn read_high_water(path: &Path) -> Result<Option<u64>, String> {
    match std::fs::read_to_string(path) {
        Ok(value) => value
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|error| format!("parse hook relay high-water {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "read hook relay high-water {}: {error}",
            path.display()
        )),
    }
}

fn read_high_water_or_quarantine(queue_dir: &Path, path: &Path) -> Result<Option<u64>, String> {
    match read_high_water(path) {
        Ok(value) => Ok(value),
        Err(error) if path.exists() => {
            quarantine_path(queue_dir, path, &error)?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn quarantine_path(queue_dir: &Path, path: &Path, error: &str) -> Result<PathBuf, String> {
    let quarantine_dir = queue_dir.join("quarantine");
    std::fs::create_dir_all(&quarantine_dir).map_err(|err| {
        format!(
            "create hook relay quarantine {}: {err}",
            quarantine_dir.display()
        )
    })?;
    let original_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("unknown");
    let quarantined_path = quarantine_dir.join(format!(
        "{}-{original_name}.corrupt",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::rename(path, &quarantined_path).map_err(|err| {
        format!(
            "quarantine hook relay file {} -> {}: {err}",
            path.display(),
            quarantined_path.display()
        )
    })?;
    let evidence = OrderedHookRelayQuarantineEvidence {
        original_path: path.to_path_buf(),
        quarantined_path: quarantined_path.clone(),
        error: error.to_string(),
        recorded_at: Utc::now(),
    };
    let evidence_path = quarantine_dir.join(format!(
        "{}.evidence.json",
        quarantined_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("quarantine")
    ));
    let encoded = serde_json::to_vec(&evidence)
        .map_err(|err| format!("serialize hook relay quarantine evidence: {err}"))?;
    publish_atomic_file(&evidence_path, &encoded, "hook relay quarantine evidence")?;
    Ok(quarantined_path)
}

fn scan_sequence_high_water(queue_dir: &Path) -> Result<u64, String> {
    let completed_path = queue_dir.join("completed-high-water");
    let mut high_water = read_high_water_or_quarantine(queue_dir, &completed_path)?.unwrap_or(0);
    for path in queue_request_paths(queue_dir)? {
        high_water = high_water.max(sequence_from_embedded_filename(&path).unwrap_or(0));
    }
    let quarantine_dir = queue_dir.join("quarantine");
    match std::fs::read_dir(&quarantine_dir) {
        Ok(entries) => {
            for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
                high_water = high_water.max(sequence_from_embedded_filename(&path).unwrap_or(0));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "read hook relay quarantine {}: {error}",
                quarantine_dir.display()
            ));
        }
    }
    Ok(high_water)
}

fn next_relay_queue_sequence(queue_dir: &Path) -> Result<u64, String> {
    let counter_path = queue_dir.join("next-sequence");
    let current = match std::fs::read_to_string(&counter_path) {
        Ok(value) => match value.trim().parse::<u64>() {
            Ok(value) => value.max(scan_sequence_high_water(queue_dir)?),
            Err(error) => {
                let message = format!(
                    "parse hook relay queue sequence {}: {error}",
                    counter_path.display()
                );
                quarantine_path(queue_dir, &counter_path, &message)?;
                scan_sequence_high_water(queue_dir)?
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            scan_sequence_high_water(queue_dir)?
        }
        Err(error) => {
            return Err(format!(
                "read hook relay queue sequence {}: {error}",
                counter_path.display()
            ));
        }
    };
    let next = current
        .checked_add(1)
        .ok_or_else(|| "hook relay queue sequence exhausted".to_string())?;
    publish_atomic_file(
        &counter_path,
        next.to_string().as_bytes(),
        "hook relay queue sequence",
    )?;
    Ok(next)
}

fn record_completed_high_water(queue_dir: &Path, sequence: u64) -> Result<(), String> {
    let path = queue_dir.join("completed-high-water");
    let current = read_high_water_or_quarantine(queue_dir, &path)?.unwrap_or(0);
    if sequence <= current {
        return Ok(());
    }
    publish_atomic_file(
        &path,
        sequence.to_string().as_bytes(),
        "hook relay completed high-water",
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn enqueue_ordered_hook_relay_request_with_binding(
    endpoint: &str,
    provider: &str,
    event: &str,
    session_id: &str,
    payload: Value,
    respond_until: Option<Instant>,
    binding: Option<HookBindingEnvelope>,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let marker_dir =
        failure_marker_dir(provider).ok_or_else(|| "runtime root is unavailable".to_string())?;
    let queue_dir = relay_queue_dir(provider, session_id)
        .ok_or_else(|| "runtime root is unavailable".to_string())?;
    let producer_lock = queue_dir.join("producer.lock");
    let Some(_producer_lock) = lock_relay_queue_file_with_mode(&producer_lock, false, false)?
    else {
        return Err("ordered hook relay producer lock was unavailable".to_string());
    };
    let request_id = uuid::Uuid::new_v4().to_string();
    let published_at = super::response_window::published_now();
    let delivery_deadline = published_at
        + chrono::Duration::from_std(DELIVERY_TTL)
            .map_err(|err| format!("convert hook relay delivery TTL: {err}"))?;
    let response = respond_until
        .map(|until| {
            Ok::<_, String>(OrderedHookRelayResponseTarget {
                path: queue_dir.join("responses").join(format!(
                    "{}-{}.response.json",
                    request_id,
                    uuid::Uuid::new_v4().simple(),
                )),
                timeout_millis: budget_millis(until),
            })
        })
        .transpose()?;
    let response_path = response.as_ref().map(|response| response.path.clone());
    let request = OrderedHookRelayRequest {
        request_id: request_id.clone(),
        published_at,
        delivery_deadline,
        endpoint: endpoint.to_string(),
        provider: provider.to_string(),
        event: event.to_string(),
        session_id: session_id.to_string(),
        payload,
        binding,
        marker_dir,
        response,
    };
    let published_nanos = published_at.timestamp_nanos_opt().unwrap_or(i64::MAX);
    let request_path = queue_dir
        .join("ingress")
        .join(format!("{published_nanos:020}-{request_id}.ingress.json"));
    let encoded = serde_json::to_vec(&request)
        .map_err(|err| format!("serialize ordered hook relay request: {err}"))?;
    publish_atomic_file(&request_path, &encoded, "ordered hook relay request")?;
    let active_count = match (
        queue_ingress_paths(&queue_dir),
        queue_request_paths(&queue_dir),
    ) {
        (Ok(ingress), Ok(requests)) => ingress.len() + requests.len(),
        (Err(error), _) | (_, Err(error)) => {
            let _ = std::fs::remove_file(&request_path);
            return Err(error);
        }
    };
    if active_count > MAX_ACTIVE_QUEUE_FILES {
        let _ = std::fs::remove_file(&request_path);
        return Err(format!(
            "ordered hook relay queue is at its active-file limit ({MAX_ACTIVE_QUEUE_FILES})"
        ));
    }
    Ok((queue_dir, response_path))
}

pub(super) fn start_ordered_hook_relay_worker(queue_dir: &Path) -> Result<(), String> {
    let Some(worker_probe) = lock_relay_queue_file(&queue_dir.join("worker.lock"), true)? else {
        // The active helper normally observes this request; the endpoint recovery
        // owner and synchronous response reprobe cover its narrow idle-exit race.
        return Ok(());
    };
    drop(worker_probe);
    let request = OrderedHookRelayWorkerRequest {
        queue_dir: queue_dir.to_path_buf(),
    };
    let encoded = serde_json::to_string(&request)
        .map_err(|err| format!("serialize non-wait hook relay worker handoff: {err}"))?;
    let executable = std::env::current_exe()
        .map_err(|err| format!("resolve non-wait hook relay worker: {err}"))?;
    let mut command = Command::new(executable);
    #[cfg(test)]
    command.args([
        "--ignored",
        "--exact",
        "services::claude_tui::hook_relay::tests::non_wait_relay_worker_subprocess_entry",
    ]);
    crate::config::test_instance::configure_reentry_command(&mut command)?;
    let child = command
        .env(NON_WAIT_RELAY_WORKER_ENV, encoded)
        .env_remove(FAILURE_MARKER_WORKER_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_reaping()
        .map_err(|err| format!("start non-wait hook relay worker: {err}"))?;
    drop(child);
    Ok(())
}

pub(super) fn handoff_non_wait_hook_event(
    endpoint: &str,
    provider: &str,
    event: &str,
    session_id: &str,
    payload: Value,
) -> Result<(), String> {
    let binding = HookBindingEnvelope::capture(provider);
    let (queue_dir, _) = enqueue_ordered_hook_relay_request_with_binding(
        endpoint,
        provider,
        event,
        session_id,
        payload,
        None,
        Some(binding),
    )?;
    start_ordered_hook_relay_worker(&queue_dir)
}

pub(super) fn handoff_ordered_hook_event_response_with_timeout(
    endpoint: &str,
    provider: &str,
    event: &str,
    session_id: &str,
    payload: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let started = Instant::now();
    let binding = HookBindingEnvelope::capture(provider);
    let (queue_dir, response_path) = enqueue_ordered_hook_relay_request_with_binding(
        endpoint,
        provider,
        event,
        session_id,
        payload,
        Some(super::response_window::first_deadline(started + timeout)),
        Some(binding),
    )?;
    let response_path = response_path
        .ok_or_else(|| "ordered hook relay response path was not allocated".to_string())?;
    start_ordered_hook_relay_worker(&queue_dir)?;
    let mut recovery_reprobed = false;
    loop {
        match std::fs::read(&response_path) {
            Ok(encoded) => {
                let _ = std::fs::remove_file(&response_path);
                return serde_json::from_slice::<OrderedHookRelayResponse>(&encoded)
                    .map_err(|err| format!("parse ordered hook relay response: {err}"))?
                    .result;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "read ordered hook relay response {}: {error}",
                    response_path.display()
                ));
            }
        }
        if super::response_window::caller_deadline_passed(started, timeout) {
            let _ = std::fs::remove_file(&response_path);
            return Err(format!(
                "ordered hook relay response timed out after {}ms",
                timeout.as_millis()
            ));
        }
        if !recovery_reprobed && started.elapsed() >= RELAY_RECOVERY_REPROBE {
            recovery_reprobed = true;
            let _ = start_ordered_hook_relay_worker(&queue_dir);
        }
        std::thread::sleep(RELAY_RESPONSE_POLL_INTERVAL);
    }
}

pub(super) fn run_ordered_hook_relay_worker_from_env(encoded: OsString) -> Result<(), String> {
    encoded
        .into_string()
        .map_err(|_| "non-wait hook relay handoff is not UTF-8".to_string())
        .and_then(|encoded| {
            serde_json::from_str::<OrderedHookRelayWorkerRequest>(&encoded)
                .map_err(|err| format!("parse non-wait hook relay handoff: {err}"))
        })
        .and_then(run_ordered_hook_relay_worker)
}

fn run_ordered_hook_relay_worker(request: OrderedHookRelayWorkerRequest) -> Result<(), String> {
    let queue_dir = request.queue_dir;
    let Some(worker_lock) = lock_relay_queue_file(&queue_dir.join("worker.lock"), true)? else {
        return Ok(());
    };
    let mut worker_lock = Some(worker_lock);
    let mut backoff = super::too_early::Backoff::default();
    let mut windows = super::too_early::CallerWindows::default();
    loop {
        promote_ordered_hook_relay_ingress(&queue_dir)?;
        let request_paths = queue_request_paths(&queue_dir)?;
        if request_paths.is_empty() {
            std::thread::sleep(RELAY_QUEUE_IDLE_GRACE);
            promote_ordered_hook_relay_ingress(&queue_dir)?;
            if queue_request_paths(&queue_dir)?.is_empty() {
                drop(worker_lock.take());
                return Ok(());
            }
            continue;
        }
        // A head the receiver keeps answering 425 waits out its backoff, unless a caller waits on
        // this queue: then the head is resent every interval so the caller's reply is not held.
        let held = backoff.holds(&request_paths[0], Instant::now());
        if held && !windows.any_open(&request_paths, Utc::now()) {
            std::thread::sleep(RELAY_IN_FLIGHT_RETRY_INTERVAL);
            continue;
        }
        let mut retry_pending = false;
        for request_path in request_paths {
            match process_ordered_hook_relay_request(&request_path)? {
                OrderedHookRelayProcessOutcome::Completed => {
                    let sequence = sequence_from_embedded_filename(&request_path).unwrap_or(0);
                    record_completed_high_water(&queue_dir, sequence)?;
                    if let Err(error) = std::fs::remove_file(&request_path) {
                        let message = format!(
                            "remove completed hook relay request {}: {error}",
                            request_path.display()
                        );
                        quarantine_path(&queue_dir, &request_path, &message)?;
                    }
                }
                OrderedHookRelayProcessOutcome::Quarantine(error) => {
                    quarantine_path(&queue_dir, &request_path, &error)?;
                }
                OrderedHookRelayProcessOutcome::Retry => {
                    retry_pending = true;
                    break;
                }
                OrderedHookRelayProcessOutcome::TooEarly => {
                    backoff.refused(&request_path, Instant::now());
                    retry_pending = true;
                    break;
                }
            }
        }
        if retry_pending {
            std::thread::sleep(RELAY_IN_FLIGHT_RETRY_INTERVAL);
        }
    }
}

fn promote_ordered_hook_relay_ingress(queue_dir: &Path) -> Result<(), String> {
    for ingress_path in queue_ingress_paths(queue_dir)? {
        let encoded = match std::fs::read(&ingress_path) {
            Ok(encoded) => encoded,
            Err(error) => {
                let message = format!(
                    "read ordered hook relay ingress {}: {error}",
                    ingress_path.display()
                );
                quarantine_path(queue_dir, &ingress_path, &message)?;
                continue;
            }
        };
        let request = match serde_json::from_slice::<OrderedHookRelayRequest>(&encoded) {
            Ok(request) => request,
            Err(error) => {
                let message = format!(
                    "parse ordered hook relay ingress {}: {error}",
                    ingress_path.display()
                );
                quarantine_path(queue_dir, &ingress_path, &message)?;
                continue;
            }
        };
        let sequence = next_relay_queue_sequence(queue_dir)?;
        let request_path = queue_dir.join(format!(
            "{sequence:020}-{}.request.json",
            request.request_id
        ));
        std::fs::rename(&ingress_path, &request_path).map_err(|error| {
            format!(
                "promote ordered hook relay ingress {} -> {}: {error}",
                ingress_path.display(),
                request_path.display()
            )
        })?;
    }
    Ok(())
}

enum OrderedHookRelayProcessOutcome {
    Completed,
    Quarantine(String),
    Retry,
    /// The receiver answered 425: the same request is resent after the head's backoff.
    TooEarly,
}

fn process_ordered_hook_relay_request(
    request_path: &Path,
) -> Result<OrderedHookRelayProcessOutcome, String> {
    let encoded = std::fs::read(request_path).map_err(|err| {
        format!(
            "read ordered hook relay request {}: {err}",
            request_path.display()
        )
    })?;
    let request = match serde_json::from_slice::<OrderedHookRelayRequest>(&encoded) {
        Ok(request) => request,
        Err(error) => {
            return Ok(OrderedHookRelayProcessOutcome::Quarantine(format!(
                "parse ordered hook relay request {}: {error}",
                request_path.display()
            )));
        }
    };
    let expired = Utc::now() >= request.delivery_deadline;
    if expired {
        let error = format!(
            "ordered hook relay delivery expired at {} before transport",
            request.delivery_deadline.to_rfc3339()
        );
        let _ = record_request_failure(&request, &error);
        return Ok(OrderedHookRelayProcessOutcome::Quarantine(error));
    }
    let respond_by =
        (request.response.as_ref()).map(|r| respond_by(request.published_at, r.timeout_millis));
    // Past `respond_by` the caller has stopped waiting, so the hook is sent as a plain observation.
    if let Some(response) =
        (request.response.as_ref()).filter(|_| may_publish(respond_by, Utc::now()))
    {
        let result = relay_hook_event_response_with_request_timeout(
            &request.endpoint,
            &request.provider,
            &request.event,
            &request.session_id,
            request.payload.clone(),
            &request.request_id,
            request.published_at,
            request.delivery_deadline,
            respond_by,
            request.binding.as_ref(),
            super::RELAY_TIMEOUT,
        );
        let pin_mismatch = result
            .as_ref()
            .err()
            .is_some_and(|error| error.contains("HTTP 409"));
        if result
            .as_ref()
            .err()
            .is_some_and(|error| error.contains("HTTP 425"))
        {
            return Ok(OrderedHookRelayProcessOutcome::TooEarly);
        }
        let encoded = serde_json::to_vec(&OrderedHookRelayResponse { result })
            .map_err(|err| format!("serialize ordered hook relay response: {err}"))?;
        if may_publish(respond_by, Utc::now()) {
            publish_atomic_file(&response.path, &encoded, "ordered hook relay response")?;
        }
        if pin_mismatch {
            let error = "receiver rejected relay request id pin with HTTP 409";
            record_request_failure(&request, error)?;
            return Ok(OrderedHookRelayProcessOutcome::Quarantine(
                error.to_string(),
            ));
        }
        return Ok(OrderedHookRelayProcessOutcome::Completed);
    }
    match relay_hook_event_with_request(
        &request.endpoint,
        &request.provider,
        &request.event,
        &request.session_id,
        request.payload.clone(),
        &request.request_id,
        request.published_at,
        request.delivery_deadline,
        respond_by,
        request.binding.as_ref(),
    ) {
        Ok(()) => Ok(OrderedHookRelayProcessOutcome::Completed),
        Err(error) => {
            if error.contains("HTTP 425") {
                return Ok(OrderedHookRelayProcessOutcome::TooEarly);
            }
            if super::transport_retry::retries(&request.provider, &request.event, &error) {
                return Ok(OrderedHookRelayProcessOutcome::Retry);
            }
            record_request_failure(&request, &error)?;
            if error.contains("HTTP 409") {
                Ok(OrderedHookRelayProcessOutcome::Quarantine(error))
            } else {
                Ok(OrderedHookRelayProcessOutcome::Completed)
            }
        }
    }
}

fn record_request_failure(request: &OrderedHookRelayRequest, error: &str) -> Result<(), String> {
    write_hook_relay_failure_marker(HookRelayFailureMarkerWriteRequest {
        marker_dir: request.marker_dir.clone(),
        marker: HookRelayFailureMarker {
            provider: request.provider.trim().to_ascii_lowercase(),
            event: request.event.clone(),
            session_id: request.session_id.clone(),
            endpoint: request.endpoint.clone(),
            error: error.to_string(),
            recorded_at: Utc::now(),
        },
    })
}

pub(crate) struct OrderedHookRelayRecoveryOwner {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for OrderedHookRelayRecoveryOwner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let join_started = Instant::now();
            tracing::info!(
                thread_finished = thread.is_finished(),
                "ordered hook relay recovery owner join begin"
            );
            match thread.join() {
                Ok(()) => tracing::info!(
                    join_latency_ms = join_started.elapsed().as_millis(),
                    "ordered hook relay recovery owner join end"
                ),
                Err(_) => tracing::warn!(
                    join_latency_ms = join_started.elapsed().as_millis(),
                    "ordered hook relay recovery owner join end after thread panic"
                ),
            }
        }
    }
}

pub(crate) fn start_ordered_hook_relay_recovery_owner() -> Option<OrderedHookRelayRecoveryOwner> {
    #[cfg(test)]
    if std::env::var_os("AGENTDESK_ROOT_DIR").is_none() {
        return None;
    }
    let runtime_root = crate::config::runtime_root()?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("hook-relay-recovery".to_string())
        .spawn(move || {
            let mut pace = recovery_pace::Pace::default();
            while !thread_stop.load(Ordering::Acquire) {
                let scan_started = Instant::now();
                let collect = pace.collect(scan_started);
                let active = match scan_ordered_hook_relay_queues(&runtime_root, collect) {
                    Ok(stats) => {
                        tracing::debug!(
                            scan_latency_ms = scan_started.elapsed().as_millis(),
                            queue_count = stats.queue_count,
                            active_queue_count = stats.active_queue_count,
                            "ordered hook relay recovery scan completed"
                        );
                        Some(stats.active_queue_count)
                    }
                    Err(error) => {
                        tracing::warn!(
                            scan_latency_ms = scan_started.elapsed().as_millis(),
                            error,
                            "ordered hook relay recovery scan failed"
                        );
                        None
                    }
                };
                let deadline = Instant::now() + recovery_pace::Pace::wait(active);
                while !thread_stop.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        })
        .ok()?;
    Some(OrderedHookRelayRecoveryOwner {
        stop,
        thread: Some(thread),
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
struct OrderedHookRelayScanStats {
    queue_count: usize,
    active_queue_count: usize,
}

/// One recovery pass; `collect` also prunes and retires each idle queue's garbage.
fn scan_ordered_hook_relay_queues(
    runtime_root: &Path,
    collect: bool,
) -> Result<OrderedHookRelayScanStats, String> {
    let mut stats = OrderedHookRelayScanStats::default();
    for provider in ["claude", "codex"] {
        let provider_root = runtime_root.join(relay_queue_subdir(provider));
        if std::fs::symlink_metadata(&provider_root)
            .ok()
            .is_some_and(|metadata| metadata.file_type().is_symlink())
        {
            continue;
        }
        let entries = match std::fs::read_dir(&provider_root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "read ordered relay provider root {}: {error}",
                    provider_root.display()
                ));
            }
        };
        for entry in entries.filter_map(Result::ok) {
            let queue_dir = entry.path();
            let metadata = match std::fs::symlink_metadata(&queue_dir) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                continue;
            }
            stats.queue_count += 1;
            if collect {
                gc_ordered_hook_relay_queue(&queue_dir);
            }
            let has_work = queue_ingress_paths(&queue_dir).is_ok_and(|paths| !paths.is_empty())
                || queue_request_paths(&queue_dir).is_ok_and(|paths| !paths.is_empty());
            if has_work {
                stats.active_queue_count += 1;
            }
            if has_work && let Err(error) = start_ordered_hook_relay_worker(&queue_dir) {
                tracing::warn!(
                    queue_dir = %queue_dir.display(),
                    error,
                    "failed to restart stranded ordered hook relay worker"
                );
            }
        }
    }
    Ok(stats)
}

fn gc_ordered_hook_relay_queue(queue_dir: &Path) {
    let Some(retention_guard) = IdleQueueRetentionGuard::acquire(queue_dir) else {
        return;
    };
    let retention = LEDGER_RETENTION;
    prune_artifact_dir(
        &queue_dir.join("quarantine"),
        MAX_QUARANTINE_FILES,
        retention,
    );
    prune_artifact_dir(
        &queue_dir.join("responses"),
        MAX_ORPHAN_RESPONSE_FILES,
        retention,
    );
    for dir in [queue_dir, &queue_dir.join("ingress")] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            let is_temp = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(".tmp."));
            if is_temp && file_is_older_than(&path, retention) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    for dir in [queue_dir.join("responses"), queue_dir.join("quarantine")] {
        let _ = std::fs::remove_dir(dir);
    }
    retention_guard.remove_if_stale_and_idle(retention);
}

fn file_is_older_than(path: &Path, age: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|elapsed| elapsed >= age)
}

#[cfg(test)]
pub(super) fn enqueue_ordered_hook_relay_request(
    endpoint: &str,
    provider: &str,
    event: &str,
    session_id: &str,
    payload: Value,
    response_timeout: Option<Duration>,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    enqueue_ordered_hook_relay_request_with_binding(
        endpoint,
        provider,
        event,
        session_id,
        payload,
        response_timeout.map(|timeout| Instant::now() + timeout),
        None,
    )
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use {
        axum::Router,
        axum::body::{Body, to_bytes},
        axum::http::{Method, Request},
        serde_json::json,
        std::io::{Read, Write},
        std::process::{Child, Command, Stdio},
        std::sync::{Arc, mpsc},
        tokio::io::{AsyncReadExt, AsyncWriteExt},
        tower::ServiceExt,
    };

    use super::*;
    #[cfg(unix)]
    use crate::services::claude_tui::hook_relay::relay_probe_tests::{
        accept_relay_request, not_a_relay, read_relay_request,
    };

    /// How long a wait for something that must happen polls before failing: a hang detector, not a
    /// bound of the contract, so a slow runner only makes a broken build fail later.
    const LIVENESS: Duration = Duration::from_secs(10);

    thread_local! {
        static SYNC_FAULT: std::cell::RefCell<Option<(&'static str, &'static str)>> = const { std::cell::RefCell::new(None) };
    }

    pub(super) fn atomic_sync_fault(label: &str, stage: &str) -> Result<(), String> {
        SYNC_FAULT.with(|fault| {
            if fault
                .borrow()
                .is_some_and(|wanted| wanted == (label, stage))
            {
                Err(format!("injected sync {label} {stage}"))
            } else {
                Ok(())
            }
        })
    }

    thread_local! {
        static SYNCED_TEMPS: std::cell::RefCell<Option<Vec<(u64, bool)>>> = const { std::cell::RefCell::new(None) };
    }

    /// While armed, records the temp file's length and whether its temp name still exists each
    /// time its own `sync_all` runs. Unarmed, it adds no I/O to the real sync.
    pub(super) struct SyncProbe<'a>(pub(super) &'a mut std::fs::File, pub(super) &'a Path);

    impl std::io::Write for SyncProbe<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.write(bytes)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush()
        }
    }

    impl SyncProbe<'_> {
        pub(super) fn sync_all(&self) -> std::io::Result<()> {
            self.0.sync_all()?;
            SYNCED_TEMPS.with(|synced| {
                if let Some(synced) = synced.borrow_mut().as_mut() {
                    synced.push((self.0.metadata()?.len(), self.1.exists()));
                }
                Ok(())
            })
        }
    }

    #[cfg(unix)]
    fn with_sync_fault<T>(label: &'static str, stage: &'static str, run: impl FnOnce() -> T) -> T {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                SYNC_FAULT.with(|fault| *fault.borrow_mut() = None);
            }
        }
        SYNC_FAULT.with(|fault| *fault.borrow_mut() = Some((label, stage)));
        let _reset = Reset;
        run()
    }

    #[cfg(unix)]
    #[test]
    fn atomic_publication_syncs_the_fully_written_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("destination");
        std::fs::write(&path, b"old").unwrap();
        SYNCED_TEMPS.with(|synced| *synced.borrow_mut() = Some(Vec::new()));
        let result = publish_atomic_file(&path, b"published", "ordered hook relay request");
        let synced = SYNCED_TEMPS
            .with(|synced| synced.borrow_mut().take())
            .unwrap();
        result.unwrap();
        assert_eq!(
            synced,
            vec![(b"published".len() as u64, true)],
            "the temp file is synced whole and before its rename"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"published");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_publication_syncs_the_parent_directory_it_renamed_into() {
        use crate::services::discord::runtime_store::parent_sync_probe::SYNCED;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("destination");
        std::fs::write(&path, b"old").unwrap();
        SYNCED.with(|synced| *synced.borrow_mut() = Some(Vec::new()));
        let result = publish_atomic_file(&path, b"published", "ordered hook relay request");
        let synced = SYNCED.with(|synced| synced.borrow_mut().take()).unwrap();
        result.unwrap();
        assert_eq!(
            synced,
            vec![dir.path().to_path_buf()],
            "the parent directory handle itself is synced"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"published");
    }

    const LOCK_HOLDER_PATH_ENV: &str = "AGENTDESK_RELAY_TEST_LOCK_HOLDER_PATH";
    const LOCK_HOLDER_READY_ENV: &str = "AGENTDESK_RELAY_TEST_LOCK_HOLDER_READY";
    const LOCK_HOLDER_RELEASE_ENV: &str = "AGENTDESK_RELAY_TEST_LOCK_HOLDER_RELEASE";

    #[cfg(unix)]
    fn request_body(request: &[u8]) -> Value {
        let request = std::str::from_utf8(request).expect("HTTP request is UTF-8");
        let (_, body) = request
            .split_once("\r\n\r\n")
            .expect("HTTP request body separator");
        serde_json::from_str(body).expect("HTTP request JSON body")
    }

    #[cfg(unix)]
    fn http_body_bounds(request: &[u8]) -> Option<(usize, usize)> {
        let headers_end = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")?;
        let body_start = headers_end + 4;
        let headers = std::str::from_utf8(&request[..headers_end]).ok()?;
        let content_length = headers.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })?;
        Some((body_start, content_length))
    }

    #[cfg(unix)]
    fn spawn_test_receiver(
        expected: usize,
    ) -> (
        String,
        mpsc::Receiver<Value>,
        std::thread::JoinHandle<usize>,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind test receiver");
        listener
            .set_nonblocking(true)
            .expect("set receiver nonblocking");
        let endpoint = format!(
            "http://{}",
            listener.local_addr().expect("test receiver address")
        );
        let (request_tx, request_rx) = mpsc::sync_channel(expected.max(1));
        let receiver = std::thread::spawn(move || {
            let deadline = Instant::now() + LIVENESS;
            let mut observed = 0usize;
            while observed < expected && Instant::now() < deadline {
                let (mut socket, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("accept test relay: {error}"),
                };
                // #5185: the listener is non-blocking so `accept` can poll, and
                // on BSD-derived platforms the accepted socket inherits
                // O_NONBLOCK from it. A non-blocking socket ignores
                // `set_read_timeout` and returns `WouldBlock` the moment the
                // client has not yet written, which the `expect` below turned
                // into a panic on this thread; the test then observed
                // `Disconnected` on `request_tx` rather than its own assertion.
                // Restore blocking mode explicitly so the read timeout is the
                // thing that bounds the wait.
                socket
                    .set_nonblocking(false)
                    .expect("restore blocking mode on accepted socket");
                socket
                    .set_read_timeout(Some(LIVENESS))
                    .expect("set receiver read timeout");
                let Some(encoded) =
                    read_relay_request(&mut socket, "relay closed before request body")
                else {
                    continue;
                };
                request_tx
                    .send(request_body(&encoded))
                    .expect("publish observed relay request");
                let response = b"HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                socket.write_all(response).expect("write test response");
                socket.flush().expect("flush test response");
                observed += 1;
            }
            observed
        });
        (endpoint, request_rx, receiver)
    }

    #[cfg(unix)]
    fn spawn_observed_receiver(
        statuses: Vec<u16>,
        observe: fn(&[u8]) -> Value,
    ) -> (
        String,
        mpsc::Receiver<Value>,
        std::thread::JoinHandle<usize>,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind status receiver");
        let endpoint = format!(
            "http://{}",
            listener.local_addr().expect("status receiver address")
        );
        let (request_tx, request_rx) = mpsc::sync_channel(statuses.len().max(1));
        let receiver = std::thread::spawn(move || {
            let mut observed = 0usize;
            for status in statuses {
                let (mut socket, encoded) =
                    accept_relay_request(&listener, LIVENESS, "status relay ended before its body");
                request_tx.send(observe(&encoded)).unwrap();
                let reason = if status == 409 {
                    "Conflict"
                } else {
                    "Accepted"
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                );
                socket.write_all(response.as_bytes()).unwrap();
                socket.flush().unwrap();
                observed += 1;
            }
            observed
        });
        (endpoint, request_rx, receiver)
    }

    #[cfg(unix)]
    fn binding_header(request: &[u8]) -> Value {
        let header = std::str::from_utf8(request)
            .unwrap()
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case(
                    crate::services::tui_prompt_dedupe::binding_context::BINDING_HEADER,
                )
                .then(|| value.trim())
            })
            .expect("every queue request carries a binding header");
        json!({"header": header, "body": request_body(request)})
    }

    #[cfg(unix)]
    #[test]
    fn binding_context_t5_capture_failure_preserves_cli_stdout_and_enqueue() {
        use crate::config::TestEnvVarGuard as Guard;
        use crate::services::tui_prompt_dedupe::binding_context::{tests::*, *};
        let (_root, _env) = fixture();
        let p = prepared();
        let _capture =
            Guard::set_path_after_shared_test_env_lock("AGENTDESK_BINDING_CONTEXT", &p.path);
        let mut oversized = std::fs::read(&p.path).unwrap();
        oversized.resize(16 * 1024 + 1, b' ');
        for bytes in [b"broken".to_vec(), oversized] {
            std::fs::write(&p.path, bytes).unwrap();
            for event in ["PostToolUse", "UserPromptSubmit", "Stop"] {
                let (endpoint, requests, receiver) =
                    spawn_observed_receiver(vec![202], binding_header);
                let mut stdout = Vec::new();
                let mut stderr = Vec::new();
                super::super::run_cli_with_io_transport_and_failure_recorder(
                    &endpoint,
                    "claude",
                    event,
                    event,
                    "relay",
                    &mut &b"{}"[..],
                    &mut stdout,
                    &mut stderr,
                    handoff_non_wait_hook_event,
                    handoff_ordered_hook_event_response_with_timeout,
                    |_, _, _, _, error| panic!("capture failure escaped as hook failure: {error}"),
                )
                .unwrap();
                assert_eq!(stdout, b"{\"suppressOutput\":true}\n");
                assert!(stderr.is_empty());
                let observed = requests.recv_timeout(LIVENESS).unwrap();
                assert_eq!(observed["body"], json!({}));
                let envelope = decode_binding_header(observed["header"].as_str().unwrap()).unwrap();
                assert_eq!(
                    envelope.context,
                    CapturedContext::Absent(AbsentReason::Corrupt)
                );
                assert_eq!(receiver.join().unwrap(), 1);
            }
        }
    }

    #[cfg(unix)]
    fn wait_until(mut predicate: impl FnMut() -> bool, label: &str) {
        let deadline = Instant::now() + LIVENESS;
        while !predicate() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(predicate(), "timed out waiting for {label}");
    }

    #[cfg(unix)]
    fn recursively_contains(root: &Path, needle: &str) -> bool {
        let Ok(entries) = std::fs::read_dir(root) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if recursively_contains(&path, needle) {
                    return true;
                }
                continue;
            }
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(needle))
                || std::fs::read(&path).ok().is_some_and(|bytes| {
                    bytes
                        .windows(needle.len())
                        .any(|part| part == needle.as_bytes())
                })
            {
                return true;
            }
        }
        false
    }

    #[cfg(unix)]
    fn spawn_worker_process(queue_dir: &Path) -> Child {
        let encoded = serde_json::to_string(&OrderedHookRelayWorkerRequest {
            queue_dir: queue_dir.to_path_buf(),
        })
        .expect("serialize worker request");
        Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--ignored",
                "--exact",
                "services::claude_tui::hook_relay::tests::non_wait_relay_worker_subprocess_entry",
            ])
            .env(NON_WAIT_RELAY_WORKER_ENV, encoded)
            .env_remove(FAILURE_MARKER_WORKER_ENV)
            .env_remove("AGENTDESK_ROOT_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn ordered relay worker process")
    }

    fn age_path(path: &Path, age: Duration) {
        let modified = std::time::SystemTime::now() - age;
        filetime::set_file_mtime(path, filetime::FileTime::from_system_time(modified)).unwrap();
    }

    fn age_queue_tree(queue_dir: &Path, age: Duration) {
        let entries = std::fs::read_dir(queue_dir)
            .unwrap()
            .flatten()
            .collect::<Vec<_>>();
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                for child in std::fs::read_dir(&path).unwrap().flatten() {
                    age_path(&child.path(), age);
                }
            }
            age_path(&path, age);
        }
        age_path(queue_dir, age);
    }

    #[test]
    fn gc_preserves_active_queue() {
        let temp_dir = tempfile::tempdir().unwrap();
        let queue_dir = temp_dir.path().join("active");
        std::fs::create_dir_all(queue_dir.join("ingress")).unwrap();
        std::fs::write(queue_dir.join("worker.lock"), b"").unwrap();
        std::fs::write(queue_dir.join("producer.lock"), b"").unwrap();
        std::fs::write(queue_dir.join("ingress/pending.ingress.json"), b"{}").unwrap();
        age_queue_tree(&queue_dir, LEDGER_RETENTION + Duration::from_secs(1));

        gc_ordered_hook_relay_queue(&queue_dir);

        assert!(queue_dir.exists());
        assert!(queue_dir.join("ingress/pending.ingress.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn corrupt_oldest_request_is_quarantined_and_later_request_drains() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(temp_dir.path());
        let (endpoint, requests, receiver) = spawn_test_receiver(1);
        let session_id = "corrupt-oldest-session";
        let (queue_dir, _) = enqueue_ordered_hook_relay_request(
            &endpoint,
            "claude",
            "PostToolUse",
            session_id,
            json!({"ordinal": 1}),
            None,
        )
        .unwrap();
        enqueue_ordered_hook_relay_request(
            &endpoint,
            "claude",
            "PostToolUse",
            session_id,
            json!({"ordinal": 2}),
            None,
        )
        .unwrap();
        promote_ordered_hook_relay_ingress(&queue_dir).unwrap();
        let pending = queue_request_paths(&queue_dir).unwrap();
        let corrupt_name = pending[0]
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap()
            .to_string();
        std::fs::write(&pending[0], b"{corrupt-json").unwrap();

        start_ordered_hook_relay_worker(&queue_dir).unwrap();
        assert_eq!(
            requests
                .recv_timeout(LIVENESS)
                .expect("later valid request must drain despite corrupt oldest")["ordinal"],
            2
        );
        wait_until(
            || queue_request_paths(&queue_dir).is_ok_and(|paths| paths.is_empty()),
            "valid request drain after quarantine",
        );
        assert_eq!(receiver.join().unwrap(), 1);
        assert!(
            recursively_contains(&queue_dir, &corrupt_name),
            "quarantine evidence must identify the corrupt request"
        );
    }

    #[cfg(unix)]
    #[test]
    fn producer_waits_for_retention_lock_and_preserves_event() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(temp_dir.path());
        let (endpoint, requests, receiver) = spawn_test_receiver(1);
        let session_id = "producer-lock-contention";
        let queue_dir = relay_queue_dir("claude", session_id).unwrap();
        std::fs::create_dir_all(&queue_dir).unwrap();
        let ready_path = temp_dir.path().join("holder-ready");
        let release_path = temp_dir.path().join("holder-release");
        let mut holder = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "services::claude_tui::hook_relay::ordered_queue::tests::producer_lock_holder_subprocess_entry",
            ])
            .env(LOCK_HOLDER_PATH_ENV, queue_dir.join("producer.lock"))
            .env(LOCK_HOLDER_READY_ENV, &ready_path)
            .env(LOCK_HOLDER_RELEASE_ENV, &release_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn producer lock holder");
        wait_until(|| ready_path.exists(), "producer lock holder readiness");

        let endpoint_for_post = endpoint.clone();
        let post = std::thread::spawn(move || {
            enqueue_ordered_hook_relay_request(
                &endpoint_for_post,
                "claude",
                "PostToolUse",
                session_id,
                json!({"ordinal": 1}),
                None,
            )
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            !post.is_finished(),
            "producer must wait while retention owns the exclusive lock"
        );

        std::fs::write(&release_path, b"release").unwrap();
        assert!(holder.wait().unwrap().success());
        let (published_queue_dir, _) = post
            .join()
            .unwrap()
            .expect("producer publishes after retention releases the lock");
        assert_eq!(published_queue_dir, queue_dir);
        assert!(
            recursively_contains(&queue_dir, ".ingress.json"),
            "the event must remain durable after lock handoff"
        );

        start_ordered_hook_relay_worker(&queue_dir).unwrap();
        let delivered = requests.recv_timeout(LIVENESS).unwrap();
        assert_eq!(receiver.join().unwrap(), 1);
        assert_eq!(delivered["ordinal"].as_u64(), Some(1));
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_ingress_is_promoted_in_published_nanos_uuid_order() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(temp_dir.path());
        let (endpoint, requests, receiver) = spawn_test_receiver(8);
        let barrier = Arc::new(std::sync::Barrier::new(8));
        std::thread::scope(|scope| {
            for ordinal in 0..8u64 {
                let endpoint = endpoint.clone();
                let barrier = Arc::clone(&barrier);
                scope.spawn(move || {
                    barrier.wait();
                    enqueue_ordered_hook_relay_request(
                        &endpoint,
                        "claude",
                        "PostToolUse",
                        "concurrent-ingress-order",
                        json!({"ordinal": ordinal}),
                        None,
                    )
                    .unwrap();
                });
            }
        });
        let queue_dir = relay_queue_dir("claude", "concurrent-ingress-order").unwrap();
        let expected = queue_ingress_paths(&queue_dir)
            .unwrap()
            .into_iter()
            .map(|path| {
                serde_json::from_slice::<OrderedHookRelayRequest>(&std::fs::read(path).unwrap())
                    .unwrap()
                    .payload["ordinal"]
                    .as_u64()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(expected.len(), 8);
        start_ordered_hook_relay_worker(&queue_dir).unwrap();
        let observed = (0..8)
            .map(|_| {
                requests.recv_timeout(LIVENESS).unwrap()["ordinal"]
                    .as_u64()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(receiver.join().unwrap(), 8);
        assert_eq!(observed, expected);
    }

    #[cfg(unix)]
    #[test]
    fn double_recovery_scanner_delivers_one_effect() {
        let temp_dir = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(temp_dir.path());
        let (endpoint, requests, receiver) = spawn_test_receiver(1);
        let first =
            crate::services::claude_tui::hook_server::publish_hook_endpoint(endpoint.clone());
        let second =
            crate::services::claude_tui::hook_server::publish_hook_endpoint(endpoint.clone());
        let (queue_dir, _) = enqueue_ordered_hook_relay_request(
            &endpoint,
            "claude",
            "PostToolUse",
            "double-scanner",
            json!({"single_effect": true}),
            None,
        )
        .unwrap();
        assert_eq!(
            requests.recv_timeout(LIVENESS).unwrap()["single_effect"],
            true
        );
        assert_eq!(receiver.join().unwrap(), 1);
        wait_until(
            || queue_request_paths(&queue_dir).is_ok_and(|paths| paths.is_empty()),
            "double-scanner drain",
        );
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            crate::services::claude_tui::hook_relay::drain_hook_relay_failure_markers(
                "claude",
                "double-scanner",
            )
            .is_empty(),
            "a second scanner must not replay the already-completed effect"
        );
        drop(second);
        drop(first);
    }

    #[test]
    #[ignore = "helper subprocess that holds the real producer flock"]
    fn producer_lock_holder_subprocess_entry() {
        let Some(lock_path) = std::env::var_os(LOCK_HOLDER_PATH_ENV) else {
            return;
        };
        let ready_path = std::env::var_os(LOCK_HOLDER_READY_ENV).unwrap();
        let release_path = PathBuf::from(std::env::var_os(LOCK_HOLDER_RELEASE_ENV).unwrap());
        let _lock = lock_relay_queue_file(Path::new(&lock_path), false)
            .unwrap()
            .expect("acquire producer lock");
        std::fs::write(ready_path, b"ready").unwrap();
        let deadline = Instant::now() + Duration::from_millis(1_200);
        while !release_path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    async fn read_async_http_request(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
        let mut encoded = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = socket.read(&mut buffer).await.expect("read proxy request");
            // A connection that is not a relay ends here; the caller's task holds that panic.
            assert!(read > 0 || !encoded.is_empty(), "not a relay request");
            assert!(read > 0, "worker closed before proxy request body");
            encoded.extend_from_slice(&buffer[..read]);
            assert!(!not_a_relay(&encoded), "not a relay request");
            if let Some((body_start, body_len)) = http_body_bounds(&encoded)
                && encoded.len() >= body_start + body_len
            {
                return encoded;
            }
        }
    }

    #[cfg(unix)]
    fn request_path(request: &[u8]) -> String {
        std::str::from_utf8(request)
            .unwrap()
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .expect("HTTP request target")
            .to_string()
    }

    #[cfg(unix)]
    fn request_header(request: &[u8], expected: &str) -> Option<String> {
        let request = std::str::from_utf8(request).ok()?;
        request.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case(expected)
                .then(|| value.trim().to_string())
        })
    }

    /// Hands one worker request to the receiver router: `(request id, path, status, body)`.
    #[cfg(unix)]
    async fn forward_actual_request(
        socket: &mut tokio::net::TcpStream,
        app: Router,
    ) -> (String, String, axum::http::StatusCode, axum::body::Bytes) {
        let encoded = read_async_http_request(socket).await;
        let path = request_path(&encoded);
        let body_start = http_body_bounds(&encoded).unwrap().0;
        let request_id = request_header(&encoded, RELAY_REQUEST_ID_HEADER)
            .expect("worker relay request id header");
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(&path)
            .header("content-type", "application/json");
        for name in [
            RELAY_REQUEST_ID_HEADER,
            RELAY_PUBLISHED_AT_HEADER,
            RELAY_DEADLINE_HEADER,
            crate::services::claude_tui::hook_server::relay_receipts::RELAY_RESPOND_BY_HEADER,
        ] {
            if let Some(value) = request_header(&encoded, name) {
                request = request.header(name, value);
            }
        }
        let response = app
            .oneshot(
                request
                    .body(Body::from(encoded[body_start..].to_vec()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (request_id, path, status, body)
    }

    #[cfg(unix)]
    async fn answer_actual_request(
        socket: &mut tokio::net::TcpStream,
        status: axum::http::StatusCode,
        body: &[u8],
    ) {
        let reason = status.canonical_reason().unwrap_or("Accepted");
        let headers = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            status.as_u16(),
            reason,
            body.len()
        );
        let _ = socket.write_all(headers.as_bytes()).await;
        let _ = socket.write_all(body).await;
        let _ = socket.flush().await;
    }

    #[cfg(unix)]
    async fn spawn_actual_receiver_proxy(
        listener: tokio::net::TcpListener,
        router: Arc<tokio::sync::RwLock<Router>>,
        accepted_tx: tokio::sync::mpsc::Sender<(String, Value)>,
        first_release: tokio::sync::oneshot::Receiver<()>,
    ) {
        let mut first_release = Some(first_release);
        for index in 0..2 {
            let (mut socket, _) = listener.accept().await.expect("accept worker relay");
            let app = router.read().await.clone();
            let (request_id, _, status, body) = forward_actual_request(&mut socket, app).await;
            let value: Value = serde_json::from_slice(&body).unwrap();
            accepted_tx.send((request_id, value)).await.unwrap();
            if index == 0 {
                let _ = first_release.take().unwrap().await;
            }
            answer_actual_request(&mut socket, status, &body).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn worker_crash_after_actual_stop_acceptance_replays_cached_receipt_once() {
        check_worker_acceptance_replay(false).await;
        check_worker_acceptance_replay(true).await;
    }

    #[cfg(unix)]
    async fn check_worker_acceptance_replay(sync_failure: bool) {
        let temp_dir = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(temp_dir.path());
        let session_id = "worker-crash-after-stop-acceptance";
        let state = crate::services::claude_tui::hook_server::HookServerState::new();
        let app = crate::services::claude_tui::hook_server::hook_receiver_router_with_state(state);
        let search = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/hooks/claude/PostToolUse?session_id={session_id}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "tool_name":"mcp__memento__recall",
                            "tool_response":{"_meta":{"searchEventId":"4308"}}
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(search.status().as_u16(), 202);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let routers = Arc::new(tokio::sync::RwLock::new(app));
        let (accepted_tx, mut accepted_rx) = tokio::sync::mpsc::channel(2);
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let proxy = tokio::spawn(spawn_actual_receiver_proxy(
            listener,
            Arc::clone(&routers),
            accepted_tx,
            release_rx,
        ));

        let enqueue = || {
            enqueue_ordered_hook_relay_request(
                &endpoint,
                "claude",
                "Stop",
                session_id,
                json!({}),
                Some(Duration::from_secs(10)),
            )
        };
        let (queue_dir, response_path) = if sync_failure {
            assert!(
                with_sync_fault("ordered hook relay request", "parent", enqueue)
                    .unwrap_err()
                    .contains("injected sync")
            );
            let queue = relay_queue_dir("claude", session_id).unwrap();
            let ingress = queue_ingress_paths(&queue).unwrap().remove(0);
            let request: OrderedHookRelayRequest =
                serde_json::from_slice(&std::fs::read(ingress).unwrap()).unwrap();
            (queue, Some(request.response.unwrap().path))
        } else {
            enqueue().unwrap()
        };
        let ingress_path = queue_ingress_paths(&queue_dir).unwrap().remove(0);
        let queued: Value = serde_json::from_slice(&std::fs::read(&ingress_path).unwrap()).unwrap();
        let request_id = queued
            .get("request_id")
            .and_then(Value::as_str)
            .expect("ordered request must persist a stable receiver idempotency key")
            .to_string();

        let mut first_worker = (!sync_failure).then(|| spawn_worker_process(&queue_dir));
        let failed_worker = sync_failure.then(|| {
            let queue_dir = queue_dir.clone();
            tokio::task::spawn_blocking(move || {
                with_sync_fault("ordered hook relay response", "parent", || {
                    run_ordered_hook_relay_worker(OrderedHookRelayWorkerRequest { queue_dir })
                })
            })
        });
        let (first_path, first_body) = tokio::time::timeout(LIVENESS, accepted_rx.recv())
            .await
            .expect("first receiver acceptance timeout")
            .expect("first receiver acceptance");
        assert_eq!(first_path, request_id);
        if let Some(worker) = first_worker.as_mut() {
            worker
                .kill()
                .expect("kill worker after receiver acceptance");
            worker.wait().expect("reap killed worker");
        }
        let _ = release_tx.send(());
        if let Some(worker) = failed_worker {
            assert!(worker.await.unwrap().unwrap_err().contains("injected sync"));
            assert!(response_path.as_ref().unwrap().exists());
        }
        let request_path = queue_request_paths(&queue_dir).unwrap().remove(0);
        assert!(
            request_path.exists(),
            "crash point must precede request removal"
        );
        let mut recovery_worker = spawn_worker_process(&queue_dir);
        let (second_path, second_body) = tokio::time::timeout(LIVENESS, accepted_rx.recv())
            .await
            .expect("recovery receiver acceptance timeout")
            .expect("recovery receiver acceptance");
        assert_eq!(second_path, request_id);
        let recovery_status = tokio::task::spawn_blocking(move || recovery_worker.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(recovery_status.success());
        proxy.await.unwrap();

        assert!(first_body.get("memento_tool_feedback_flush").is_some());
        assert!(second_body.get("memento_tool_feedback_flush").is_some());
        assert!(
            !request_path.exists(),
            "recovery worker removes the request only after cached acceptance"
        );
        let response_path = response_path.unwrap();
        let response: OrderedHookRelayResponse =
            serde_json::from_slice(&std::fs::read(response_path).unwrap()).unwrap();
        assert!(
            response
                .result
                .as_ref()
                .is_ok_and(|body| body.get("memento_tool_feedback_flush").is_some()),
            "durable worker response must retain the accepted Stop flush"
        );

        let followup = routers
            .read()
            .await
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/hooks/claude/Stop?session_id={session_id}"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(followup.status().as_u16(), 202);
        let followup_body: Value =
            serde_json::from_slice(&to_bytes(followup.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert!(
            followup_body.get("memento_tool_feedback_flush").is_some(),
            "worker-crash replay must leave the sole Stop retry available to the next fresh boundary"
        );
    }

    #[cfg(unix)]
    mod too_early_tests;
    #[cfg(unix)]
    mod tq_tests;
}
