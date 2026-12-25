use std::io::Read;

use super::*;
use crate::services::codex_tui::session::checkpoint::{ScanStats, boundary};

pub(super) fn scan_codex_records(
    mut file: std::fs::File,
    start_offset: u64,
    end: Option<u64>,
) -> Result<(u64, ScanStats), String> {
    let len = file.metadata().map_err(|error| error.to_string())?.len();
    let end = end.unwrap_or(len);
    if start_offset > end || end > len {
        return Err("Codex scan range beyond source".to_string());
    }
    let mut offset = boundary(&mut file, start_offset).map_err(|error| error.to_string())?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| error.to_string())?;
    let mut reader = std::io::BufReader::new(file.take(end - offset));
    let mut line = String::new();
    let mut stats = ScanStats::default();
    loop {
        line.clear();
        let line_start_offset = offset;
        let bytes_read = reader
            .read_line(&mut line)
            .map_err(|error| error.to_string())?;
        if bytes_read == 0 || !line.ends_with('\n') {
            return Ok((line_start_offset, stats));
        }
        offset = offset.saturating_add(bytes_read as u64);
        let json = serde_json::from_str::<serde_json::Value>(line.trim()).ok();
        if let Some(json) = &json {
            let _ = crate::services::codex_tui::busy_inject::observe_native_file(
                reader.get_ref().get_ref(),
                line_start_offset,
                json,
            );
        }
        stats.observe(bytes_read, json.as_ref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_idle_rollout_scan_preserves_partial_trailing_jsonl() {
        let dir = tempfile::tempdir().expect("temp dir");
        let rollout = dir.path().join("rollout.jsonl");
        let complete = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"s1\"}}\n";
        let partial =
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\"";
        std::fs::write(&rollout, format!("{complete}{partial}")).expect("write rollout");

        let file = std::fs::File::open(&rollout).expect("open rollout");
        let (end, _) = scan_codex_records(file, 0, None).expect("scan partial");
        assert_eq!(end, complete.len() as u64);
    }

    #[test]
    fn codex_idle_rollout_scan_holds_an_offset_past_the_source() {
        let dir = tempfile::tempdir().expect("temp dir");
        let rollout = dir.path().join("rollout.jsonl");
        let prompt = "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"after shrink\"}]}}\n";
        std::fs::write(&rollout, prompt).expect("write rollout");

        let file = std::fs::File::open(&rollout).expect("open rollout");
        assert!(
            scan_codex_records(file, 99_999, None).is_err(),
            "a stale source cursor must not grant a scan from zero"
        );
    }
}
