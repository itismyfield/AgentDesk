use crate::services::session_host::session_temp_path;
use std::path::Path;

pub fn bootstrap(tmux: &str, path: &Path, session: Option<String>) -> Option<u64> {
    use crate::services::codex_tui::session::checkpoint::{ScanStats, Source};
    use crate::services::tui_prompt_dedupe as dedupe;
    let start = (|| {
        let (source, mut file) = Source::open(tmux, path, session).ok()?;
        let observed_session = codex_rollout_session_id(path);
        if source
            .session_id
            .as_ref()
            .zip(observed_session.as_ref())
            .is_some_and(|(a, b)| a != b)
        {
            return None;
        }
        if let Some(start) = dedupe::codex_restore_scan_floor(tmux, path) {
            return Some(start);
        }
        let plan = dedupe::prepare_codex_restore(tmux, source.clone()).ok()?;
        let mut offset = 0;
        let mut total = ScanStats::default();
        while offset < source.complete_end {
            source.check(tmux).ok()?;
            let mut end = crate::services::codex_tui::session::checkpoint::boundary(
                &mut file,
                (offset + 64 * 1024).min(source.complete_end),
            )
            .ok()?;
            if end == offset {
                end = source.complete_end;
            }
            let (scanned, stats) = super::idle_transcript_scan::scan_codex_records(
                file.try_clone().ok()?,
                offset,
                Some(end),
            )
            .ok()?;
            if scanned != end {
                return None;
            }
            total.add(stats);
            offset = end;
        }
        dedupe::finish_codex_restore(tmux, plan, total).ok()
    })();
    if start.is_none() {
        tracing::warn!(
            status = "unknown_pending",
            "Codex bootstrap observation remains pending"
        );
    }
    start
}

fn relay_checkpoint(tmux: &str, native: &Path) -> (Option<String>, Option<u64>) {
    let path = session_temp_path(tmux, "jsonl");
    if crate::services::codex_tui::session::codex_tui_rollout_paths_same(Path::new(&path), native) {
        return (None, None);
    }
    let end = std::fs::metadata(&path)
        .ok()
        .and_then(|metadata| {
            crate::services::codex_tui::session::checkpoint::at(Path::new(&path), metadata.len())
                .ok()
        })
        .unwrap_or(0);
    (Some(path), Some(end))
}

fn codex_rollout_session_id(rollout_path: &Path) -> Option<String> {
    let file = std::fs::File::open(rollout_path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut first_line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut first_line).ok()?;
    if !first_line.ends_with('\n') {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(first_line.trim()).ok()?;
    if value.get("type").and_then(serde_json::Value::as_str) != Some("session_meta") {
        return None;
    }
    value
        .get("payload")
        .and_then(|payload| payload.get("id"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

pub fn codex_tui_rehydrated_binding_from_rollout_path(
    tmux_session_name: &str,
    rollout_path: &Path,
    session_id: Option<String>,
) -> Option<crate::services::tui_prompt_dedupe::TuiRuntimeBinding> {
    use crate::services::tui_prompt_dedupe::TuiRuntimeBinding;
    if !rollout_path.exists()
        || crate::services::codex_tui::rollout_index::rollout_is_subagent(rollout_path)
    {
        return None;
    }
    let relay = relay_checkpoint(tmux_session_name, rollout_path);
    let session_id = session_id.or_else(|| codex_rollout_session_id(rollout_path));
    let input_start = bootstrap(tmux_session_name, rollout_path, session_id.clone())?;
    Some(TuiRuntimeBinding::codex(
        rollout_path,
        session_id,
        input_start,
        relay,
    ))
}
