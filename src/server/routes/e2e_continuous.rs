use std::path::{Path, PathBuf};

use axum::Json;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

const MAX_FILE_BYTES: u64 = 1024 * 1024;

enum Gap {
    NoData(String),
    Unknown(String),
}

pub(super) async fn latest() -> Json<Value> {
    let state = crate::config::runtime_root()
        .and_then(|root| Some(root.parent()?.join("e2e-continuous/state")));
    let agy = state.as_ref().map(|state| state.join("agy"));
    Json(json!({"deploy": cell(state).await, "agy": cell(agy).await}))
}

async fn cell(dir: Option<PathBuf>) -> Value {
    let Some(dir) = dir else {
        let gap = Gap::Unknown("runtime_root_unavailable".into());
        return cell_body(None, None, Some(gap));
    };
    let (enabled, status_gap) = split(read(&dir, "status", enabled).await);
    let (run, summary_gap) = split(read(&dir, "summary", run).await);
    let gap = match (status_gap, summary_gap) {
        (Some(Gap::NoData(_)), Some(summary @ Gap::Unknown(_))) => Some(summary),
        (status, summary) => status.or(summary),
    };
    cell_body(enabled, run, gap)
}

fn split(read: Result<Value, Gap>) -> (Option<Value>, Option<Gap>) {
    match read {
        Ok(value) => (Some(value), None),
        Err(gap) => (None, Some(gap)),
    }
}

fn cell_body(enabled: Option<Value>, run: Option<Value>, gap: Option<Gap>) -> Value {
    let (data, data_reason) = match gap {
        None => ("ok", None),
        Some(Gap::NoData(reason)) => ("no_data", Some(reason)),
        Some(Gap::Unknown(reason)) => ("unknown", Some(reason)),
    };
    json!({"data": data, "data_reason": data_reason, "enabled": enabled, "run": run})
}

async fn read(dir: &Path, name: &str, pick: fn(&Value) -> Option<Value>) -> Result<Value, Gap> {
    let unknown = |what: &str| Gap::Unknown(format!("{name}_{what}"));
    let path = dir.join(format!("{name}.json"));
    match tokio::fs::metadata(&path).await {
        Ok(meta) if meta.is_file() => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Gap::NoData(format!("{name}_missing")));
        }
        _ => return Err(unknown("unreadable")),
    }
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| unknown("unreadable"))?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| unknown("unreadable"))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(unknown("too_large"));
    }
    let value = serde_json::from_slice(&bytes)
        .map(Value::Object)
        .map_err(|_| unknown("malformed"))?;
    if value["schema_version"].as_u64() != Some(1) {
        return Err(unknown("unsupported_schema"));
    }
    pick(&value).ok_or_else(|| unknown("malformed"))
}

fn enabled(status: &Value) -> Option<Value> {
    status["enabled"].as_bool().map(Value::Bool)
}

fn run(summary: &Value) -> Option<Value> {
    let scenarios = summary["occurrences"]
        .as_array()?
        .iter()
        .map(|row| {
            row.is_object().then(|| {
                json!({
                    "scenario": text(&row["scenario"]),
                    "status": text(&row["status"]),
                    "answers": number(&row["answers"]),
                    "elapsed_s": number(&row["elapsed_s"]),
                    "tokens": number(&row["tokens"]),
                })
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let head = summary["head"]
        .as_str()
        .filter(|head| head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit()));
    Some(json!({
        "run_id": text(&summary["run_id"]),
        "head": head,
        "started_at": number(&summary["started_at"]),
        "completed_at": number(&summary["completed_at"]),
        "result": text(&summary["result"]),
        "reason": text(&summary["reason"]),
        "scenarios": scenarios,
    }))
}

fn number(value: &Value) -> Option<&Value> {
    Some(value).filter(|value| value.is_number())
}

fn text(value: &Value) -> Option<String> {
    let value = value.as_str()?;
    let is_path = value.split_whitespace().any(|word| {
        word.contains('\\')
            || word.matches('/').count() > 1
            || (word.contains('/') && word.contains('.'))
            || word
                .split_once('/')
                .is_some_and(|(before, _)| !before.ends_with(|c: char| c.is_ascii_alphanumeric()))
    });
    let is_channel = value
        .split(|c: char| !c.is_ascii_digit())
        .any(|digits| digits.len() >= 15);
    if is_path || is_channel {
        return Some("redacted".into());
    }
    Some(value.chars().take(200).collect())
}
