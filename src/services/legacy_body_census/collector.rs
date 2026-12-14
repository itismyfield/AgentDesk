use super::{
    evaluation,
    history::{MAX_JOURNAL_BYTES, MAX_JOURNAL_FILES, journal_header},
    window::Window,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    path::Path,
    time::SystemTime,
};

const MAX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_STARTUP_FILES: usize = 4096;

#[derive(Default)]
pub struct Collector {
    closed: BTreeMap<String, (u64, String)>,
    known_violation: Option<Value>,
    previous_cut: Option<i64>,
}

fn problem(errors: &mut Vec<String>, reason: &str) {
    if !errors.iter().any(|old| old == reason) {
        errors.push(reason.to_owned());
    }
}

fn boot_file_seconds(id: &str) -> Option<i64> {
    let (pid, seconds) = id.split_once('-')?;
    (pid.parse::<u32>().ok()? > 0).then_some(i64::try_from(seconds.parse::<u64>().ok()?).ok()?)
}

fn locked_start(path: &Path, id: &str) -> Option<i64> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(513)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 512 {
        return None;
    }
    let started = std::str::from_utf8(&bytes)
        .ok()?
        .strip_prefix("started_at=")?
        .strip_suffix('\n')?;
    let at = chrono::DateTime::parse_from_rfc3339(started)
        .ok()?
        .timestamp_millis();
    (boot_file_seconds(id)?.checked_mul(1000)? <= at).then_some(at)
}

fn startup_inventory(
    root: &Path,
    epoch: Option<i64>,
    current_doctor: Option<&str>,
) -> Option<(Vec<Value>, Vec<String>)> {
    let mut reports = BTreeMap::new();
    let mut markers = BTreeMap::new();
    let mut locks = BTreeMap::new();
    for (index, entry) in fs::read_dir(root.join("runtime/doctor/startup"))
        .ok()?
        .enumerate()
    {
        if index >= MAX_STARTUP_FILES {
            return None;
        }
        let path = entry.ok()?.path();
        let Some(ext @ ("json" | "boot" | "lock")) = path.extension().and_then(|s| s.to_str())
        else {
            continue;
        };
        let id = path.file_stem()?.to_str()?.to_owned();
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_JOURNAL_BYTES {
            return None;
        }
        if ext == "lock" {
            locks.insert(id, (path, meta.modified().ok()?));
            continue;
        }
        let data: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        let at = chrono::DateTime::parse_from_rfc3339(data["started_at"].as_str()?)
            .ok()?
            .timestamp_millis();
        if data["schema_version"] != 1 || data["boot_id"] != id {
            return None;
        }
        if ext == "boot"
            && data["kind"] == "boot_start"
            && boot_file_seconds(&id)
                .and_then(|seconds| seconds.checked_mul(1000))
                .is_some_and(|start| start <= at)
        {
            markers.insert(id, at);
        } else if ext == "json" && data["run_context"] == "startup_once" {
            reports.insert(id, at);
        } else {
            return None;
        }
    }
    reports.extend(markers);
    let mut historical_gaps = Vec::new();
    for (id, (path, modified)) in locks {
        if reports.contains_key(&id) {
            continue;
        }
        if let Some(at) = locked_start(&path, &id) {
            reports.insert(id, at);
            continue;
        }
        let before_epoch = epoch.is_some_and(|epoch| {
            boot_file_seconds(&id)
                .and_then(|seconds| seconds.checked_add(1)?.checked_mul(1000))
                .is_some_and(|latest| latest <= epoch)
                && modified
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .ok()
                    .and_then(|modified| i64::try_from(modified.as_millis()).ok())
                    .is_some_and(|modified| modified < epoch)
        });
        if !before_epoch || current_doctor == Some(id.as_str()) {
            return None;
        }
        historical_gaps.push(id);
    }
    let starts = reports
        .into_iter()
        .map(|(id, at)| json!({"doctor_boot_id":id,"started_at_ms":at}))
        .collect::<Vec<_>>();
    (!starts.is_empty()).then_some((starts, historical_gaps))
}

fn recovered_before(file: &Value, stamp: &Value, epoch: i64) -> bool {
    stamp["bytes"] == file["cut_bytes"]
        && stamp["sha256"] == file["digest"]
        && file["header"]["started_at_ms"]
            .as_i64()
            .is_none_or(|at| at < epoch)
        && file["end"]["ended_at_ms"]
            .as_i64()
            .is_none_or(|at| at < epoch)
        && file["targets"].as_array().is_some_and(|targets| {
            targets
                .iter()
                .all(|target| target["at_ms"].as_i64().is_some_and(|at| at < epoch))
        })
        && file["buckets"].as_array().is_some_and(|buckets| {
            buckets.iter().all(|bucket| {
                bucket["bucket_end_ms"]
                    .as_i64()
                    .is_some_and(|at| at <= epoch)
            })
        })
}

impl Collector {
    pub(super) fn collect(
        &mut self,
        root: &Path,
        current: &str,
        now_ms: i64,
        state: Option<&super::Shared>,
    ) -> Value {
        // Capture the producer watermark before file I/O; a drained prefix can still have queued records.
        let live_journal = state.map(|state| {
            let state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            json!({"boot_id":state.window.boot_id,"enqueued_cut":state.window.cut,"invalid":state.window.invalid})
        }).unwrap_or(Value::Null);
        let mut errors = Vec::new();
        let mut truncated = false;
        let mut journals = Vec::new();
        let mut budget = MAX_BYTES;
        // Only capture handles and lengths under the writer lock; parsing never holds it.
        let captured = (|| -> std::io::Result<Vec<(String, File, u64)>> {
            let gate = File::open(root.join("legacy_body_census/writer.lock"))?;
            gate.try_lock_shared().map_err(std::io::Error::other)?;
            let mut handles = Vec::new();
            for entry in fs::read_dir(root.join("legacy_body_census"))? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                    continue;
                }
                if handles.len() >= MAX_JOURNAL_FILES {
                    return Err(std::io::Error::other("inventory limit"));
                }
                let meta = fs::symlink_metadata(&path)?;
                if !meta.is_file() {
                    return Err(std::io::Error::other("nonregular journal"));
                }
                handles.push((
                    path.file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    File::open(path)?,
                    meta.len(),
                ));
            }
            handles.sort_by_key(|(id, _, _)| id != current);
            Ok(handles)
        })();
        let mut epoch_start = None;
        match captured {
            Err(_) => problem(&mut errors, "JOURNAL_INVENTORY_UNAVAILABLE"),
            Ok(handles) => {
                for (id, file, cut) in handles {
                    let mut file_errors = Vec::new();
                    let length = cut.min(MAX_JOURNAL_BYTES).min(budget);
                    budget -= length;
                    if length != cut {
                        truncated = true;
                    }
                    let mut bytes = Vec::new();
                    if file.take(length).read_to_end(&mut bytes).is_err()
                        || bytes.len() as u64 != length
                    {
                        problem(&mut file_errors, "JOURNAL_READ_FAILED");
                    }
                    let digest = hex::encode(Sha256::digest(&bytes));
                    let mut lines = bytes.split_inclusive(|byte| *byte == b'\n');
                    let header = lines.next().and_then(|line| journal_header(line, &id));
                    if bytes.last() != Some(&b'\n') && length == cut {
                        problem(&mut file_errors, "JOURNAL_TRUNCATED");
                    }
                    let header = header.unwrap_or_else(|| {
                        problem(&mut file_errors, "JOURNAL_HEADER_INVALID");
                        Value::Null
                    });
                    if id == current {
                        epoch_start = header["coverage_start"]["started_at_ms"].as_i64();
                    }
                    let mut window = Window::new(id.clone());
                    window.invalid = !file_errors.is_empty() || length != cut;
                    let (mut targets, mut buckets, mut selection, mut end) =
                        (Vec::new(), Vec::new(), Value::Null, Value::Null);
                    for line in lines {
                        if !line.ends_with(b"\n") {
                            break;
                        }
                        let Ok(record) = serde_json::from_slice::<Value>(line) else {
                            problem(&mut file_errors, "JOURNAL_INVALID_JSON");
                            window.invalid = true;
                            continue;
                        };
                        if end.is_object() && record["kind"] != "drain" {
                            window.invalid = true;
                        }
                        window.observe(&record);
                        match record["kind"].as_str() {
                            Some("target") => {
                                if evaluation::is_violation(&record) {
                                    let start = epoch_start;
                                    if start.is_none()
                                        || record["at_ms"]
                                            .as_i64()
                                            .is_none_or(|at| at >= start.unwrap_or(i64::MIN))
                                    {
                                        let earlier =
                                            self.known_violation.as_ref().is_none_or(|old| {
                                                record["at_ms"].as_i64().unwrap_or(i64::MIN)
                                                    < old["at_ms"].as_i64().unwrap_or(i64::MIN)
                                            });
                                        if earlier {
                                            self.known_violation = Some(record.clone());
                                        }
                                    }
                                }
                                if targets.len() < 2048 {
                                    targets.push(record);
                                } else {
                                    truncated = true;
                                }
                            }
                            Some("selection") => {
                                if !selection.is_null() && selection != record {
                                    problem(&mut file_errors, "SELECTION_HISTORY_CONFLICT");
                                }
                                selection = record;
                            }
                            Some("denominator") => buckets.push(record),
                            Some("end") => end = record,
                            Some("drain" | "boot_ready") => {}
                            Some("observation_invalid" | "invalid") => {
                                problem(&mut file_errors, "OBSERVATION_INVALID")
                            }
                            _ => problem(&mut file_errors, "RECORD_SCHEMA_UNKNOWN"),
                        }
                    }
                    if let Some(prior) = self.closed.get(&id)
                        && *prior != (cut, digest.clone())
                    {
                        problem(&mut file_errors, "CLOSED_JOURNAL_CHANGED");
                    }
                    if window.closed && !window.invalid {
                        self.closed
                            .entry(id.clone())
                            .or_insert((cut, digest.clone()));
                    }
                    let recorded = json!({"header":header,"cut_bytes":cut,"digest":digest,
                        "window":window.report(Some(current)),"selection":selection,"targets":targets,
                        "buckets":buckets,"end":end});
                    journals.push((id, recorded, file_errors));
                }
            }
        }
        for id in self.closed.keys() {
            if !journals
                .iter()
                .any(|(_, file, _)| file["header"]["boot_id"] == *id)
            {
                problem(&mut errors, "CLOSED_JOURNAL_MISSING");
            }
        }
        let header = journals
            .iter()
            .find(|(id, _, _)| id == current)
            .map(|(_, file, _)| file["header"].clone())
            .unwrap_or(Value::Null);
        let anchor = header["coverage_start"].clone();
        let recovery = journals
            .iter()
            .find(|(id, file, _)| {
                anchor["boot_id"] == *id
                    && file["header"]["coverage_start"] == anchor
                    && file["header"]["started_at_ms"] == anchor["started_at_ms"]
                    && file["header"]["host"] == header["host"]
                    && file["header"]["root_reason"] == "HISTORY_RECOVERY_EPOCH"
            })
            .and_then(|(_, file, _)| file["header"]["recovered_history"].as_object())
            .cloned()
            .unwrap_or_default();
        if header["recovered_history"]
            .as_object()
            .is_some_and(|stamps| *stamps != recovery)
        {
            problem(&mut errors, "JOURNAL_RECOVERY_UNVERIFIED");
        }
        let mut unmatched: BTreeSet<_> = recovery.keys().map(String::as_str).collect();
        let mut historical_damage = Vec::new();
        let mut files = Vec::new();
        for (id, file, file_errors) in journals {
            if id != current
                && let Some(stamp) = recovery.get(&id)
                && file_errors.iter().any(|reason| {
                    matches!(
                        reason.as_str(),
                        "JOURNAL_TRUNCATED" | "JOURNAL_HEADER_INVALID"
                    )
                })
                && !file_errors.iter().any(|reason| {
                    matches!(
                        reason.as_str(),
                        "JOURNAL_READ_FAILED" | "CLOSED_JOURNAL_CHANGED"
                    )
                })
                && epoch_start.is_some_and(|at| recovered_before(&file, stamp, at))
            {
                unmatched.remove(id.as_str());
                let violation = file["targets"].as_array().and_then(|targets| {
                    targets.iter().find(|event| evaluation::is_violation(event))
                });
                historical_damage.push(json!({"boot_id":id,"stamp":stamp,"errors":file_errors,
                    "prior_status":if violation.is_some() {"FAIL"} else {"INCONCLUSIVE"},
                    "known_violation":violation}));
                continue;
            }
            for reason in file_errors {
                problem(&mut errors, &reason);
            }
            files.push(file);
        }
        if !unmatched.is_empty() {
            problem(&mut errors, "JOURNAL_RECOVERY_UNVERIFIED");
        }
        let (starts, historical_start_gaps) =
            startup_inventory(root, epoch_start, header["doctor_boot_id"].as_str())
                .unwrap_or_default();
        let inventory_available = !starts.is_empty();
        if !inventory_available {
            problem(&mut errors, "START_INVENTORY_UNAVAILABLE");
        }
        if self.previous_cut.is_some_and(|old| now_ms < old) {
            problem(&mut errors, "CLOCK_REVERSED");
        }
        self.previous_cut = Some(now_ms);
        let mut value = json!({"schema_version":1,"policy_version":1,"live_journal":live_journal,"host":header["host"],
            "process_role":"server","current_boot_id":current,"build_sha":header["build_sha"],
            "census_hash":header["census_hash"],"probe_coverage":header["probe_coverage"],"pending_probes":header["pending_probes"],
            "static_instrumentation":header["static_instrumentation"],
            "started_at_ms":header["started_at_ms"],"coverage_start":anchor,"cut_ms":now_ms,"stale_snapshot":false,
            "read_error":errors.iter().any(|reason| reason.starts_with("JOURNAL_") || reason == "START_INVENTORY_UNAVAILABLE"),
            "inventory_source":{"source":"doctor/startup","version":1,"from_ms":anchor["started_at_ms"],"to_ms":now_ms,"available":inventory_available},
            "doctor_starts":starts,"boot_files":files,"errors":errors,"evidence_truncated":truncated,
            "known_violation":self.known_violation,"historical_journal_damage":historical_damage,
            "historical_start_gaps":historical_start_gaps});
        if serde_json::to_vec(&value).map_or(true, |bytes| bytes.len() > 1024 * 1024) {
            value["evidence_truncated"] = json!(true);
            value["boot_files"] = json!([]);
        }
        evaluate_host(&mut value, now_ms);
        value
    }
}

fn evaluate_host(value: &mut Value, now: i64) {
    let report = evaluation::host(
        value,
        now,
        value["build_sha"].as_str().unwrap_or(""),
        value["census_hash"].as_str().unwrap_or(""),
    );
    value["local_evaluation"] = report;
}

#[cfg(any(test, feature = "test-support"))]
impl Collector {
    pub fn fixture(&mut self, root: &Path, current: &str, now: i64) -> Value {
        let mut value = self.collect(root, current, now, None);
        let cut = value["boot_files"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|file| file["header"]["boot_id"] == current)
            .map(|file| file["window"]["cut"].clone())
            .unwrap_or(Value::Null);
        value["live_journal"] = json!({"boot_id":current,"enqueued_cut":cut,"invalid":false});
        evaluate_host(&mut value, now);
        value
    }

    #[cfg(test)]
    pub(crate) fn collect_for_test(
        &mut self,
        root: &Path,
        current: &str,
        now_ms: i64,
        state: Option<&super::Shared>,
    ) -> Value {
        self.collect(root, current, now_ms, state)
    }
}
