use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::SystemTime;

use anyhow::Context;

pub(super) use crate::services::claude_tui::hook_output_guard::configured_claude_projects_root;
use crate::services::tui_o::writer::nightly_replay::scan_claude_transcripts;

pub(super) async fn run(root: Option<PathBuf>) -> anyhow::Result<()> {
    let summary = tokio::task::spawn_blocking(move || {
        let as_of = SystemTime::now();
        let candidates = transcript_candidates(root)?;
        Ok::<_, anyhow::Error>(scan_claude_transcripts(candidates, as_of))
    })
    .await??;
    tracing::info!(
        "tui_o nightly replay transcripts={} blocked={} halted={}",
        summary.scanned,
        summary.blocked,
        summary.read_failed
    );
    for (path, line) in summary.blocked_locations {
        tracing::warn!(?path, line, "tui_o nightly replay blocked");
    }
    Ok(())
}

fn transcript_candidates(root: Option<PathBuf>) -> anyhow::Result<Vec<PathBuf>> {
    let mut directories: Vec<_> = root.into_iter().collect();
    let mut candidates = Vec::new();
    while let Some(directory) = directories.pop() {
        let entries = match fs::read_dir(&directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            result => {
                result.with_context(|| format!("reading Claude projects at {directory:?}"))?
            }
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "jsonl") {
                candidates.push(path);
            }
        }
    }
    Ok(candidates)
}
