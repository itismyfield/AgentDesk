//! Idle-detector reads of a transcript tail, widened until a whole record or a turn boundary is in
//! view so one oversized record never hides the progress behind it.
use super::*;
/// The widest tail these reads load before calling the answer unknown.
const MAX_PROGRESS_TAIL_BYTES: u64 = 16 * 1024 * 1024;

pub fn latest_provider_record_unix_nanos(provider: &ProviderKind, path: &Path) -> Option<i64> {
    widen(path, MAX_PROGRESS_TAIL_BYTES, |window| {
        let found = latest_record_in(provider, &window.lines);
        (found.is_some() || window.window_covers_file).then_some(found)
    })
    .flatten()
}

/// Re-reads a growing tail until `judge` can answer; `None` past `max` bytes or on a read error.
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
