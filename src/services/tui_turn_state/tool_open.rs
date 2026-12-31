use super::*;
const MAX_PROGRESS_TAIL_BYTES: u64 = 16 * 1024 * 1024;

fn record_time(json: Value) -> Option<i64> {
    ["/timestamp", "/payload/timestamp"]
        .iter()
        .filter_map(|pointer| json.pointer(pointer)?.as_str())
        .find_map(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
        .and_then(|time| time.timestamp_nanos_opt())
}

pub fn latest_provider_record_unix_nanos(provider: &ProviderKind, path: &Path) -> Option<i64> {
    widen(path, MAX_PROGRESS_TAIL_BYTES, |window| {
        let records = window
            .lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap_or(Value::Null));
        let found = match provider {
            ProviderKind::Claude => claude_meta::last_activity(records).and_then(record_time),
            ProviderKind::Codex => records
                .rev()
                .filter(codex_record_is_conversation)
                .find_map(record_time),
            _ => None,
        };
        (found.is_some() || window.window_covers_file).then_some(found)
    })
    .flatten()
}

pub(super) fn widen<T>(
    path: &Path,
    max: u64,
    mut judge: impl FnMut(JsonlTailWindow) -> Option<T>,
) -> Option<T> {
    let mut bytes = TURN_STATE_TAIL_BYTES;
    loop {
        let window = read_recent_jsonl_window(path, bytes).ok()?;
        if let Some(found) = judge(window) {
            return Some(found);
        }
        if bytes >= max {
            return None;
        }
        bytes = (bytes * 4).min(max);
    }
}
