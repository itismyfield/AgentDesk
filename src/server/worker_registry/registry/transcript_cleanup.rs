use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime};

use sqlx::PgPool;
use uuid::Uuid;

use crate::services::maintenance::transcript_cleanup::{
    self, TranscriptProtection, TranscriptProvider,
};
use crate::services::tui_input::human_frame::history::v2::transcript_evidence;

const EVERY: Duration = Duration::from_secs(24 * 3_600);
const DB_WAIT: Duration = Duration::from_secs(5);

fn cadence() -> tokio::time::Interval {
    let mut timer = tokio::time::interval(EVERY);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer
}

pub(super) async fn run(pool: Arc<PgPool>, shutdown: Arc<AtomicBool>) {
    let mut timer = cadence();
    loop {
        timer.tick().await;
        if shutdown.load(Ordering::Acquire) {
            return;
        }
        if crate::config::test_instance::requested() {
            continue;
        }
        let (Some(home), Some(runtime_root)) = (dirs::home_dir(), crate::config::runtime_root())
        else {
            continue;
        };
        let shutdown = shutdown.clone();
        let pool = pool.clone();
        let runtime = tokio::runtime::Handle::current();
        let worker = tokio::task::spawn_blocking(move || {
            let mut lookup = |provider| {
                if shutdown.load(Ordering::Acquire) {
                    return None;
                }
                runtime.block_on(protection(&pool, provider, &runtime_root))
            };
            let report = transcript_cleanup::cleanup(&home, SystemTime::now(), &mut lookup);
            tracing::info!(
                codex_deleted_files = report.codex_deleted_files,
                codex_freed_bytes = report.codex_freed_bytes,
                agy_deleted_dirs = report.agy_deleted_dirs,
                agy_freed_bytes = report.agy_freed_bytes,
                "local transcript retention checked"
            );
        });
        drop(worker.await);
    }
}

async fn protection(
    pool: &PgPool,
    provider: TranscriptProvider,
    runtime_root: &std::path::Path,
) -> Option<TranscriptProtection> {
    let load = async {
        let ids = crate::db::dispatched_sessions::load_live_bound_session_ids_pg(pool)
            .await
            .ok()?;
        let stored = if matches!(provider, TranscriptProvider::Codex) {
            let paths: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT hosted_execution->'source_ref'->>'initial_source'
                 FROM sessions WHERE provider = 'codex'
                 AND hosted_execution->'source_ref'->>'initial_source' IS NOT NULL",
            )
            .fetch_all(pool)
            .await
            .ok()?;
            paths
        } else {
            Vec::new()
        };
        Some((ids, stored))
    };
    let (ids, stored) = tokio::time::timeout(DB_WAIT, load).await.ok()??;
    let ids = ids
        .into_iter()
        .filter_map(|id| Uuid::parse_str(id.trim()).ok())
        .collect();
    let mut evidence = TranscriptProtection {
        ids,
        paths: Default::default(),
    };
    let mut seen = transcript_evidence::protected_paths().ok()?;
    seen.extend(stored.into_iter().map(PathBuf::from));
    for path in &seen {
        if !path.is_absolute() {
            return None;
        }
        match path.canonicalize() {
            Ok(resolved) => {
                evidence.paths.insert(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        if let Some(id) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.get(stem.len().checked_sub(36)?..))
            .and_then(|id| Uuid::parse_str(id).ok())
        {
            evidence.ids.insert(id);
        }
    }
    evidence.paths.extend(seen);
    if matches!(provider, TranscriptProvider::Agy) {
        evidence
            .ids
            .extend(crate::services::agy_acp::protected_conversation_ids(runtime_root).ok()?);
        if !no_unattributed_agy_process() {
            return None;
        }
    }
    Some(evidence)
}

fn no_unattributed_agy_process() -> bool {
    let output = std::process::Command::new("/bin/ps")
        .args(["-axww", "-o", "pid=", "-o", "comm="])
        .output();
    output.is_ok_and(|output| {
        output.status.success()
            && output.stderr.is_empty()
            && no_agy_process(&output.stdout, std::process::id())
    })
}

fn no_agy_process(output: &[u8], self_pid: u32) -> bool {
    let Ok(lines) = std::str::from_utf8(output) else {
        return false;
    };
    let mut self_listed = false;
    for line in lines.lines() {
        let Some((pid, command)) = line.trim().split_once(char::is_whitespace) else {
            return false;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            return false;
        };
        let Some(command) = std::path::Path::new(command.trim())
            .file_name()
            .and_then(|name| name.to_str())
        else {
            return false;
        };
        let command = command
            .trim_matches(['[', ']', '(', ')'])
            .to_ascii_lowercase();
        if !command.chars().any(char::is_alphanumeric)
            || matches!(command.as_str(), "unknown" | "null" | "agy" | "agy.exe")
            || command.contains("antigravity")
            || command.starts_with("agy-")
        {
            return false;
        }
        self_listed |= pid == self_pid;
    }
    self_listed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn due_at_boot_and_at_each_day() {
        let first = tokio::time::Instant::now();
        let mut timer = cadence();
        assert_eq!(timer.tick().await, first);
        tokio::time::advance(EVERY).await;
        assert_eq!(timer.tick().await, first + EVERY);
    }

    #[test]
    fn unreadable_and_live_provider_process_list_protects_ambiguous_agy() {
        assert!(no_agy_process(
            b" 100 /fixture/dcserver\n 101 /fixture/helper\n",
            100
        ));
        assert!(!no_agy_process(b" 101 /fixture/helper\n", 100));
        assert!(!no_agy_process(
            b" 100 /fixture/dcserver\n 101 /fixture/agy\n",
            100
        ));
        assert!(!no_agy_process(
            b" 100 /fixture/dcserver\n ? unknown\n",
            100
        ));
    }
}
