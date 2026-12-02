//! Read Codex model metadata from the exact rollout already bound to a Legacy turn.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::strict_parent_session_file;
use crate::services::agent_protocol::codex_payload_turn_id;

const MAX_CONTEXT_SCAN_BYTES: u64 = 1024 * 1024;

pub struct CodexModel {
    pub model: Option<String>,
    pub effort: Option<String>,
}

pub(crate) fn context(value: &Value) -> Option<(&str, Option<&str>, Option<&str>)> {
    if value.get("type")?.as_str()? != "turn_context" {
        return None;
    }
    let payload = value.get("payload")?;
    let turn = codex_payload_turn_id(payload)?;
    let settings = payload.pointer("/collaboration_mode/settings");
    let model = text(payload.get("model")).or_else(|| text(settings?.get("model")));
    let effort = text(payload.get("effort")).or_else(|| text(settings?.get("reasoning_effort")));
    Some((turn, model, effort))
}

fn text(value: Option<&Value>) -> Option<&str> {
    let value = value?.as_str()?.trim();
    (!value.is_empty()).then_some(value)
}

pub fn read(
    path: &Path,
    session_id: &str,
    turn_start_offset: Option<u64>,
    native_turn_id: Option<&str>,
    started: DateTime<Utc>,
    ended: DateTime<Utc>,
) -> Option<CodexModel> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let offset = turn_start_offset.or_else(|| native_turn_id.map(|_| len))?;
    if offset > len {
        return None;
    }
    strict_parent_session_file(&file, session_id).ok()?;

    // The native ID can identify a context before an offset advanced past the prompt.
    let floor = if native_turn_id.is_some() {
        offset.saturating_sub(MAX_CONTEXT_SCAN_BYTES)
    } else {
        offset
    };
    let ceiling = len.min(offset.saturating_add(MAX_CONTEXT_SCAN_BYTES));
    let mut partial_record = false;
    if let Some(previous) = floor.checked_sub(1) {
        file.seek(SeekFrom::Start(previous)).ok()?;
        let mut byte = [0];
        file.read_exact(&mut byte).ok()?;
        partial_record = byte[0] != b'\n';
        if partial_record && native_turn_id.is_none() {
            return None;
        }
    } else {
        file.seek(SeekFrom::Start(floor)).ok()?;
    }

    let mut reader = BufReader::new(file.take(ceiling - floor));
    let mut line = Vec::new();
    if partial_record {
        reader.read_until(b'\n', &mut line).ok()?;
    }
    let mut own_turn = native_turn_id.map(str::to_owned);
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line).ok()?;
        if !line.ends_with(b"\n") {
            return None;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let record: Value = serde_json::from_slice(&line).ok()?;
        let payload = record.get("payload");
        let event = if record["type"] == "event_msg" {
            record.pointer("/payload/type").and_then(Value::as_str)
        } else {
            None
        };
        let in_turn_time = || {
            record["timestamp"]
                .as_str()
                .and_then(|stamp| stamp.parse::<DateTime<Utc>>().ok())
                .is_some_and(|stamp| (started..=ended).contains(&stamp))
        };

        if native_turn_id.is_none() {
            match event {
                Some("task_started") if own_turn.is_none() && in_turn_time() => {
                    let payload = payload?;
                    let id = codex_payload_turn_id(payload)?;
                    if text(payload.get("root_turn_id")).is_some_and(|root| root != id) {
                        return None;
                    }
                    own_turn = Some(id.to_owned());
                }
                Some("task_started" | "task_complete" | "turn_aborted") => return None,
                _ => {}
            }
        } else if matches!(event, Some("task_complete" | "turn_aborted"))
            && payload.and_then(codex_payload_turn_id) == native_turn_id
        {
            return None;
        }

        if let Some((id, model, effort)) = context(&record)
            && Some(id) == own_turn.as_deref()
            && (native_turn_id.is_some() || in_turn_time())
            && (model.is_some() || effort.is_some())
        {
            return Some(CodexModel {
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
            });
        }
    }
}
