use super::{path, v2::reader};
use serde_json::{Value, json};
use std::time::Instant;

pub fn measure(sessions: &[String]) -> Result<(Value, Value), String> {
    let path = path()?;
    let start = Instant::now();
    reader::known(&path, &[]).ok_or("history decode")?;
    let decode_ns = start.elapsed().as_nanos();
    let start = Instant::now();
    let owned = reader::unscoped_store(&path)?.ok_or("owned history")?;
    let owned_ns = start.elapsed().as_nanos();
    let start = Instant::now();
    let mut notices = Vec::with_capacity(sessions.len());
    for session in sessions {
        notices.push(
            reader::notice_rows(&path, session)?
                .ok_or("notice selection")?
                .len(),
        );
    }
    let notice_ns = start.elapsed().as_nanos();
    let appends = owned.entries.iter().filter_map(|e| e.append.as_ref());
    let receipts = appends
        .clone()
        .filter(|a| a["receipt"]["start"].is_u64())
        .count();
    let events: usize = owned.entries.iter().map(|e| e.events.len()).sum();
    Ok((
        json!([
            owned.entries.len(),
            appends.count(),
            receipts,
            events,
            notices
        ]),
        json!({"decode_ns":decode_ns,"owned_ns":owned_ns,"notice_ns":notice_ns}),
    ))
}
