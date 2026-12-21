use super::*;
use crate::services::discord::outbound::delivery_record::parked_owner::finish_confirmed_parked_owners;
use crate::services::session_host::{
    session_temp_path,
};

pub(super) fn bootstrap(tmux: &str, path: &Path, session: Option<String>) -> Option<u64> {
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
        let custody = dedupe::codex_restore_has_custody(tmux).ok()?;
        if custody && !custody_source_matches(tmux, path, source.session_id.as_deref())? {
            return None;
        }
        if let Some((start, restored)) = dedupe::codex_restore_scan_floor(tmux, path) {
            return (!custody || restored).then_some(start);
        }
        finish_confirmed_parked_owners(tmux, None);
        let plan = dedupe::prepare_codex_restore(tmux, source.clone(), custody).ok()?;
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
            let (scan, stats) = super::super::idle_transcript_scan::scan_codex_records(
                file.try_clone().ok()?,
                offset,
                Some(end),
                false,
                offset,
            )
            .ok()?;
            if !matches!(scan, CodexIdleRolloutScan::NoPrompt { offset } if offset == end) {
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

pub(super) fn relay_checkpoint(tmux: &str, native: &Path) -> (Option<String>, Option<u64>) {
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

fn custody_source_matches(tmux: &str, path: &Path, session: Option<&str>) -> Option<bool> {
    use crate::services::discord::inflight;
    let mut linked = crate::services::codex_tui::session::read_codex_tui_rollout_marker(tmux)
        .is_some_and(|marker| {
            crate::services::codex_tui::session::codex_tui_rollout_paths_same(
                &marker.rollout_path,
                path,
            ) && marker
                .session_id
                .as_deref()
                .zip(session)
                .is_some_and(|(a, b)| a == b)
        });
    let root = inflight::inflight_runtime_root()?;
    let entries = match std::fs::read_dir(root.join("codex")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(linked),
        Err(_) => return None,
    };
    for entry in entries {
        let path_entry = entry.ok()?.path();
        let Some(channel) = path_entry
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.parse().ok())
        else {
            continue;
        };
        let Some(row) =
            inflight::load_inflight_state_read_only_result(&ProviderKind::Codex, channel).ok()?
        else {
            continue;
        };
        if row.tmux_session_name.as_deref() == Some(tmux)
            && (row.output_path.as_deref().is_some_and(|saved| {
                !crate::services::codex_tui::session::codex_tui_rollout_paths_same(
                    Path::new(saved),
                    path,
                )
            }) || row
                .session_id
                .as_deref()
                .zip(session)
                .is_some_and(|(a, b)| a != b))
        {
            return Some(false);
        }
        linked |= row.tmux_session_name.as_deref() == Some(tmux)
            && row.output_path.as_deref().is_some_and(|saved| {
                crate::services::codex_tui::session::codex_tui_rollout_paths_same(
                    Path::new(saved),
                    path,
                )
            })
            && row
                .session_id
                .as_deref()
                .zip(session)
                .is_some_and(|(a, b)| a == b);
    }
    Some(linked)
}

pub(in crate::services::discord::tui_prompt_relay) fn codex_rollout_session_id(
    rollout_path: &Path,
) -> Option<String> {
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

/// Only an exact native receipt can classify an already delivered span.
pub(in crate::services::discord::tui_prompt_relay) fn span_delivery_kind(
    channel: u64,
    path: &Path,
    span: (u64, u64),
) -> crate::services::codex_tui::session::checkpoint::ObservationKind {
    use crate::services::codex_tui::session::checkpoint::ObservationKind::{Delegated, Unknown};
    use crate::services::discord::{inflight, outbound::delivery_record as dr};
    let Some(row) = inflight::load_inflight_state_read_only(&ProviderKind::Codex, channel) else {
        return Unknown;
    };
    let Some(captured) = inflight::CodexRange::from_retained_tui_terminal(&row) else {
        return Unknown;
    };
    if captured.source.range != span
        || captured.receipt_source_path() != std::fs::canonicalize(path).ok()
    {
        return Unknown;
    }
    if dr::read_record(
        &ProviderKind::Codex,
        captured.source.offset_authority_channel_id,
    )
    .is_some_and(|record| {
        record.confirmed_deliveries.iter().any(|receipt| {
            receipt.source == captured.source
                && captured.confirmed_receipt_for_captured_row(&row, receipt.message_id)
        })
    }) {
        Delegated
    } else {
        Unknown
    }
}
