use super::evidence::Stamp;
use crate::services::agent_protocol::claude_record::{ClaudeKind as Kind, ClaudeRecord};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const WINDOW: u64 = 256 * 1024;
const QUIET_STOP: &str = r#"{"suppressOutput":true}"#;

pub(super) fn closed_since(path: &Path, stamp: &Stamp, native: &str, since: DateTime<Utc>) -> bool {
    let Some(records) = tail(path, stamp) else {
        return false;
    };
    let mut rest = records
        .iter()
        .rev()
        .map(ClaudeRecord::new)
        .skip_while(|row| matches!(row.kind, Kind::FileHistory | Kind::LastPrompt));
    let (Some(duration), Some(summary)) = (rest.next(), rest.next()) else {
        return false;
    };
    let Some(stop) = summary.quiet_stop_summary() else {
        return false;
    };
    if duration.kind != Kind::TurnDuration {
        return false;
    }
    let mut relay = 0;
    for record in rest {
        if record.kind == Kind::Assistant {
            return relay == 1
                && at(record.raw).is_some_and(|seen| seen >= since)
                && at(summary.raw) >= Some(since);
        }
        if record.kind != Kind::Attachment {
            return false;
        }
        let output = &record.raw["attachment"];
        if output["toolUseID"].as_str() == Some(stop) || output["hookEvent"] == "Stop" {
            if output["toolUseID"].as_str() != Some(stop) || !quiet_relay_stop(output, native) {
                return false;
            }
            relay += 1;
        }
    }
    false
}

pub(super) fn quiet_relay_stop(output: &Value, native: &str) -> bool {
    let command = output["command"].as_str().unwrap_or_default();
    output["type"] == "hook_success"
        && output["hookEvent"] == "Stop"
        && output["hookName"] == "Stop"
        && command.contains("claude-hook-relay")
        && command.contains(&format!("--session-id {native}"))
        && output["stdout"].as_str().map(str::trim) == Some(QUIET_STOP)
}

fn at(record: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(record["timestamp"].as_str()?)
        .ok()
        .map(|seen| seen.to_utc())
}

fn tail(path: &Path, stamp: &Stamp) -> Option<Vec<Value>> {
    let mut records = tail_records(&mut File::open(path).ok()?, stamp.len)?;
    records.retain(|record| !crate::services::tui_turn_state::claude_sidechain_record(record));
    (Stamp::read(path).as_ref() == Some(stamp)).then_some(records)
}

pub(super) fn tail_records(file: &mut File, len: u64) -> Option<Vec<Value>> {
    let start = len.saturating_sub(WINDOW);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut reader = BufReader::new(file.take(len - start));
    let mut line = Vec::new();
    if start > 0 {
        reader.read_until(b'\n', &mut line).ok()?;
        line.clear();
    }
    let mut records = Vec::new();
    while reader.read_until(b'\n', &mut line).ok()? > 0 {
        if !line.ends_with(b"\n") {
            return None;
        }
        records.push(serde_json::from_slice(&line).ok()?);
        line.clear();
    }
    Some(records)
}
