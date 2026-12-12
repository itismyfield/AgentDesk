use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use anyhow::Context;
use sqlx::PgPool;

use super::{MaintenanceFuture, MaintenanceJob, MaintenanceSchedule, WorkerExecutionScope};
use crate::services::claude_tui::hook_output_guard::configured_claude_projects_root;
use crate::services::tui_o::writer::nightly_replay::scan_claude_transcripts;

pub(super) struct TuiONightlyReplayJob {
    pub(super) projects_root: Option<PathBuf>,
}

impl TuiONightlyReplayJob {
    pub(super) fn configured() -> Self {
        Self {
            projects_root: configured_claude_projects_root(),
        }
    }
}

impl MaintenanceJob for TuiONightlyReplayJob {
    fn name(&self) -> &'static str {
        "tui_o_nightly_replay"
    }

    fn schedule(&self) -> MaintenanceSchedule {
        MaintenanceSchedule::every(Duration::from_secs(24 * 60 * 60), Duration::ZERO)
    }

    fn scope(&self) -> WorkerExecutionScope {
        WorkerExecutionScope::WorkerLocal
    }

    fn run<'a>(&'a self, _pool: &'a PgPool) -> MaintenanceFuture<'a> {
        Box::pin(async {
            let root = self.projects_root.clone();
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
        })
    }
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
