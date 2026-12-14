use super::{Shared, inherited, invalidate};
use crate::services::process_boot::Boot;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
    time::{Duration, SystemTime},
};

pub(super) const MAX_JOURNAL_FILES: usize = 4096;
pub(super) const MAX_JOURNAL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_HEADER_BYTES: u64 = 64 * 1024;
const MAX_RECOVERED_JOURNALS: usize = 32;

pub(super) fn journal_header(first: &[u8], id: &str) -> Option<Value> {
    if !first.ends_with(b"\n") || uuid::Uuid::parse_str(id).is_err() {
        return None;
    }
    let header: Value = serde_json::from_slice(first).ok()?;
    (header["kind"] == "header" && header["boot_id"] == id).then_some(header)
}

fn recoverable_history(
    dir: &Path,
    boot: &Boot,
    host: &Value,
    already_recovered: &Map<String, Value>,
) -> io::Result<Map<String, Value>> {
    let mut recovered = already_recovered.clone();
    let mut budget = MAX_JOURNAL_BYTES;
    if host.as_str().is_none() {
        return Ok(recovered);
    }
    for (index, entry) in fs::read_dir(dir)?.enumerate() {
        if index >= MAX_JOURNAL_FILES {
            return Err(io::Error::other("journal recovery inventory limit"));
        }
        let path = entry?.path();
        let Some(id) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        else {
            continue;
        };
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl")
            || id == boot.id
            || recovered.contains_key(id)
        {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        let older = meta
            .modified()?
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
            .and_then(|age| i64::try_from(age.as_millis()).ok())
            .is_some_and(|modified| modified < boot.started_at_ms);
        if !meta.is_file() || !older {
            continue;
        }
        let mut file = File::open(&path)?;
        let mut first = Vec::new();
        BufReader::new((&mut file).take(MAX_HEADER_BYTES)).read_until(b'\n', &mut first)?;
        let header = journal_header(&first, id);
        if header.as_ref().is_some_and(|header| {
            header["host"] != *host
                || header["started_at_ms"]
                    .as_i64()
                    .is_none_or(|at| at >= boot.started_at_ms)
        }) {
            continue;
        }
        let mut last = [0];
        let terminated = meta.len() != 0 && {
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            last[0] == b'\n'
        };
        if header.is_some() && terminated {
            continue;
        }
        if (first.len() as u64 == MAX_HEADER_BYTES && !first.ends_with(b"\n"))
            || recovered.len() >= MAX_RECOVERED_JOURNALS
            || meta.len() > budget
        {
            return Err(io::Error::other("journal recovery evidence limit"));
        }
        file.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        file.take(meta.len() + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != meta.len() {
            return Err(io::Error::other("journal changed during recovery"));
        }
        budget -= meta.len();
        recovered.insert(
            id.to_owned(),
            json!({"bytes":meta.len(),"sha256":hex::encode(Sha256::digest(&bytes))}),
        );
    }
    Ok(recovered)
}

pub(super) fn append_line(file: &mut impl Write, record: &Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    file.write_all(&bytes)
}

pub(super) fn append_synced(file: &mut File, record: &Value) -> std::io::Result<()> {
    append_line(file, record)?;
    file.sync_data()
}

fn predecessor(dir: &Path, boot: &Boot, host: &Value, state: &Shared) -> Option<Value> {
    let mut identity = None;
    let result = (|| -> Result<Value, &'static str> {
        let head = dir.join("HEAD");
        if !fs::symlink_metadata(&head).is_ok_and(|meta| meta.is_file()) {
            return Err("HEAD_UNAVAILABLE");
        }
        let pointer: Value =
            serde_json::from_slice(&fs::read(head).map_err(|_| "HEAD_UNREADABLE")?)
                .map_err(|_| "HEAD_INVALID")?;
        let id = pointer["boot_id"].as_str().ok_or("HEAD_INVALID")?;
        if uuid::Uuid::parse_str(id).is_err() || id == boot.id {
            return Err("HEAD_INVALID");
        }
        identity = Some(id.to_owned());
        let path = dir.join(format!("{id}.jsonl"));
        let meta = fs::symlink_metadata(&path)
            .ok()
            .filter(|meta| meta.is_file())
            .ok_or("HISTORY_NONREGULAR_FILE")?;
        if meta.len() > MAX_JOURNAL_BYTES {
            return Err("HISTORY_EVIDENCE_LIMIT");
        }
        let mut reader = BufReader::new(
            File::open(&path)
                .map_err(|_| "HISTORY_READ_FAILED")?
                .take(meta.len()),
        );
        let mut first = Vec::new();
        reader
            .read_until(b'\n', &mut first)
            .map_err(|_| "HISTORY_READ_FAILED")?;
        if !first.ends_with(b"\n") {
            return Err("HISTORY_HEADER_MISSING");
        }
        if pointer["header_digest"] != hex::encode(Sha256::digest(&first)) {
            return Err("HISTORY_HEADER_DIGEST_MISMATCH");
        }
        let header: Value = serde_json::from_slice(&first).map_err(|_| "HISTORY_INVALID_JSON")?;
        if header["kind"] != "header"
            || header["schema_version"] != 1
            || header["observation_policy_version"] != 1
            || header["boot_id"] != id
            || header["started_at_ms"].as_i64().is_none()
        {
            return Err("HISTORY_HEADER_INVALID");
        }
        if host.as_str().is_none() || header["host"] != *host || header["process_role"] != "server"
        {
            return Err("HISTORY_HOST_OR_ROLE_MISMATCH");
        }
        let mut window = super::window::Window::new(id.to_owned());
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) if !line.ends_with(b"\n") => {
                    inherited(state, Some(id), "HISTORY_TRUNCATED");
                    window.invalid = true;
                    break;
                }
                Err(_) => {
                    inherited(state, Some(id), "HISTORY_READ_FAILED");
                    window.invalid = true;
                    break;
                }
                Ok(_) => {}
            }
            let record = serde_json::from_slice::<Value>(&line);
            if let Ok(record) = &record {
                window.observe(record);
            } else {
                window.invalid = true;
            }
            match record {
                Ok(record) if record["kind"] == "observation_invalid" => {
                    inherited(state, Some(id), "HISTORY_INVALIDATED")
                }
                Ok(record) if record["kind"].is_string() => {}
                _ => inherited(state, Some(id), "HISTORY_INVALID_JSON"),
            }
        }
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .predecessor_window = window.report(None);
        Ok(header)
    })();
    match result {
        Ok(header) => Some(header),
        Err(cause) => {
            inherited(state, identity.as_deref(), "PREDECESSOR_UNKNOWN");
            inherited(state, identity.as_deref(), cause);
            None
        }
    }
}

pub(super) fn prepare(
    root: &Path,
    boot: &Boot,
    doctor: Option<String>,
    state: &Shared,
) -> Result<File, &'static str> {
    prepare_with_sync(
        root,
        boot,
        doctor,
        state,
        crate::services::discord::runtime_store::fsync_parent_dir,
    )
}

pub(super) fn prepare_with_sync(
    root: &Path,
    boot: &Boot,
    doctor: Option<String>,
    state: &Shared,
    sync_parent: fn(&Path) -> std::io::Result<()>,
) -> Result<File, &'static str> {
    let dir = root.join("legacy_body_census");
    fs::create_dir_all(&dir).map_err(|_| "JOURNAL_DIRECTORY_FAILED")?;
    let _lock = lock_writer(root).map_err(|_| "JOURNAL_LOCK_FAILED")?;
    let host = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .header["host"]
        .clone();
    let previous = if host.as_str().is_some() {
        predecessor(&dir, boot, &host, state)
    } else {
        invalidate(state, "HOST_IDENTITY_UNKNOWN");
        None
    };
    let previous_id = previous
        .as_ref()
        .and_then(|header| header["boot_id"].as_str());
    let old_recovery = previous
        .as_ref()
        .and_then(|header| header["recovered_history"].as_object())
        .cloned()
        .unwrap_or_default();
    let recovered = recoverable_history(&dir, boot, &host, &old_recovery)
        .unwrap_or_else(|_| old_recovery.clone());
    let new_epoch = recovered.len() > old_recovery.len();
    let predecessor = previous_id.filter(|_| !new_epoch);
    if new_epoch {
        inherited(state, previous_id, "HISTORY_RECOVERY_EPOCH");
    }
    let doctor = doctor.or_else(|| {
        crate::runtime_layout::boot_id::current_boot_id_at(root)
            .ok()
            .filter(|id| id.split('-').next() == Some(std::process::id().to_string().as_str()))
    });
    if doctor.is_none() {
        invalidate(state, "DOCTOR_BOOT_ID_UNAVAILABLE");
    }
    let own_start = json!({"boot_id":boot.id,"started_at_ms":boot.started_at_ms});
    let coverage_start = match (new_epoch, previous.as_ref()) {
        (false, Some(parent))
            if parent["coverage_start"]
                .as_object()
                .is_some_and(|value| value.len() == 2)
                && parent["coverage_start"]["boot_id"]
                    .as_str()
                    .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
                && parent["coverage_start"]["started_at_ms"].as_i64().is_some() =>
        {
            parent["coverage_start"].clone()
        }
        (false, Some(parent)) => {
            inherited(state, parent["boot_id"].as_str(), "HISTORY_EPOCH_UNKNOWN");
            own_start
        }
        _ => own_start,
    };
    let build_sha =
        crate::services::release_source::health_json(false)["deployed_repo_head"].clone();
    let probes = super::manifest::snapshot_for_build(root, &build_sha);
    let status = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let header = json!({
        "kind":"header", "schema_version":1, "observation_policy_version":1,
        "process_role":"server", "host":host, "boot_id":boot.id,
        "doctor_boot_id":doctor, "predecessor_boot_id":predecessor,
        "root_reason":if host.is_null() { json!("HOST_IDENTITY_UNKNOWN") } else if new_epoch { json!("HISTORY_RECOVERY_EPOCH") } else if predecessor.is_none() { json!("PREDECESSOR_UNKNOWN") } else { Value::Null },
        "coverage_start":coverage_start, "recovered_history":recovered,
        "started_at_ms":boot.started_at_ms,
        "build_sha":build_sha,
        "census_hash":probes["census_hash"], "probe_coverage":probes["coverage"],
        "static_instrumentation":{"schema_version":1,"complete":probes["instrumentation_complete"],
            "manifest_error":probes["error"],"pending":probes["pending"],"census_hash":probes["census_hash"]},
        "pending_probes":probes["pending"], "manifest_error":probes["error"],
        "startup_reasons":status.own_reasons, "history_problems":status.history_problems,
    });
    drop(status);
    let path = dir.join(format!("{}.jsonl", boot.id));
    let mut draft = tempfile::NamedTempFile::new_in(&dir).map_err(|_| "JOURNAL_CREATE_FAILED")?;
    append_synced(draft.as_file_mut(), &header).map_err(|_| "HEADER_WRITE_FAILED")?;
    let file = draft
        .persist_noclobber(&path)
        .map_err(|_| "JOURNAL_CREATE_FAILED")?;
    let synced = sync_parent(&path).is_ok();
    if !synced {
        invalidate(state, "DIRECTORY_SYNC_FAILED");
    }
    let pointer = json!({"boot_id":boot.id,"header_digest":hex::encode(Sha256::digest(format!("{header}\n").as_bytes()))});
    let published = synced
        && crate::services::discord::runtime_store::atomic_write(
            &dir.join("HEAD"),
            &pointer.to_string(),
        )
        .is_ok()
        && sync_parent(&dir.join("HEAD")).is_ok();
    if synced && !published {
        invalidate(state, "HEAD_WRITE_FAILED");
    }
    let mut status = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    status.header = header;
    status.ready = published;
    Ok(file)
}

/// When the window of the published journal began; `None` when no census ever ran under `root`.
pub fn coverage_start(root: &Path) -> std::io::Result<Option<SystemTime>> {
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    let dir = root.join("legacy_body_census");
    if !dir.try_exists()? {
        return Ok(None);
    }
    let head: Value = serde_json::from_slice(&fs::read(dir.join("HEAD"))?)?;
    let id = head["boot_id"]
        .as_str()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .ok_or_else(invalid)?;
    let mut line = Vec::new();
    BufReader::new(File::open(dir.join(format!("{id}.jsonl")))?).read_until(b'\n', &mut line)?;
    if head["header_digest"] != hex::encode(Sha256::digest(&line)) {
        return Err(invalid());
    }
    let header: Value = serde_json::from_slice(&line)?;
    let start = header["coverage_start"]["started_at_ms"].as_u64();
    start
        .and_then(|ms| SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ms)))
        .map(Some)
        .ok_or_else(invalid)
}

pub(super) fn lock_writer(root: &Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("legacy_body_census/writer.lock"))?;
    file.lock()?;
    Ok(file)
}

#[cfg(test)]
pub(crate) fn append_line_for_test(file: &mut impl Write, record: &Value) -> std::io::Result<()> {
    append_line(file, record)
}

#[cfg(test)]
pub(crate) fn prepare_with_sync_for_test(
    root: &Path,
    boot: &Boot,
    doctor: Option<String>,
    state: &Shared,
    sync_parent: fn(&Path) -> std::io::Result<()>,
) -> Result<File, &'static str> {
    prepare_with_sync(root, boot, doctor, state, sync_parent)
}
