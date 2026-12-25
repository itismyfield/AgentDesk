use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::runtime_store;

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub(super) struct TurnMetric {
    pub turn_id: Option<String>,
    pub channel_id: u64,
    pub provider: String,
    pub timestamp: String, // ISO 8601
    pub duration_secs: Option<f64>,
    pub model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub memory_input_tokens: Option<u64>,
    pub memory_output_tokens: Option<u64>,
}

pub(super) fn recovered_turn_duration_ms(started_at: Option<&str>) -> Option<i64> {
    let started_at = started_at?.trim();
    if started_at.is_empty() {
        return None;
    }
    let parsed = chrono::NaiveDateTime::parse_from_str(started_at, "%Y-%m-%d %H:%M:%S").ok()?;
    let elapsed = chrono::Local::now().naive_local() - parsed;
    Some(elapsed.num_milliseconds().max(0))
}

fn metrics_dir() -> Option<PathBuf> {
    runtime_store::agentdesk_root().map(|root| root.join("metrics"))
}

pub(super) fn record_turn(metric: &TurnMetric, repeated: bool) {
    let (Some(dir), Some(date)) = (metrics_dir(), metric.timestamp.get(..10)) else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(format!("{date}.jsonl"));
    if repeated && holds_turn(&path, metric) {
        return;
    }
    let Ok(json) = serde_json::to_string(metric) else {
        return;
    };
    let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let _ = file.write_all(format!("{json}\n").as_bytes());
}

fn holds_turn(path: &Path, metric: &TurnMetric) -> bool {
    fs::read_to_string(path).is_ok_and(|text| {
        text.lines()
            .filter_map(|line| serde_json::from_str::<TurnMetric>(line).ok())
            .any(|saved| saved.turn_id == metric.turn_id)
    })
}
