use crate::services::git::worktree_cleanup::{PreservedCounts, record_preserved};
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::Result;

use super::runtime_results;
use super::worktree_orphan_sweep::{
    collect_live_host_paths, has_live_host_owner, record_removal, remove_orphan_worktree,
};

const APPROVED_NAME_PREFIXES: &[&str] = &["adk-", "agentdesk-"];
const MIN_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
const MAX_ACTIVITY_WALK_DEPTH: usize = 8;
const MAX_ACTIVITY_WALK_ENTRIES: usize = 1_024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub scanned: u64,
    pub keep_active: u64,
    pub keep_fresh: u64,
    pub keep_non_matching: u64,
    pub removed: u64,
    pub errors: u64,
    pub preserved: PreservedCounts,
}

fn is_sweep_candidate(basename: &str) -> bool {
    APPROVED_NAME_PREFIXES
        .iter()
        .any(|prefix| basename.starts_with(prefix))
}

fn is_stale(last_activity: SystemTime, now: SystemTime, min_age: Duration) -> bool {
    now.duration_since(last_activity)
        .is_ok_and(|age| age > min_age)
}

pub async fn run(pool: Option<&sqlx::PgPool>) -> Result<()> {
    tokio::task::spawn_blocking(|| {
        if let Some(root) = crate::config::runtime_root() {
            runtime_results::sweep(&root, SystemTime::now());
        }
    })
    .await?;
    let tmp_root = std::env::temp_dir();
    let report = run_inner(&tmp_root, pool).await?;
    tracing::info!(
        target: "maintenance",
        job = "storage.tmp_pipeline_sweep",
        tmp_root = %tmp_root.display(),
        scanned = report.scanned,
        keep_active = report.keep_active,
        keep_fresh = report.keep_fresh,
        keep_non_matching = report.keep_non_matching,
        removed = report.removed,
        errors = report.errors,
        preserved = ?report.preserved,
        "tmp_pipeline_sweep completed"
    );
    Ok(())
}

fn try_or_warn<T>(
    result: std::io::Result<T>,
    report: &mut SweepReport,
    path: &Path,
    message: &str,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(
                target: "maintenance",
                job = "storage.tmp_pipeline_sweep",
                path = %path.display(),
                error = %error,
                "{message}"
            );
            report.errors += 1;
            None
        }
    }
}

async fn run_inner(tmp_root: &Path, pool: Option<&sqlx::PgPool>) -> Result<SweepReport> {
    let mut report = SweepReport::default();

    let Some(canonical_root) = try_or_warn(
        std::fs::canonicalize(tmp_root),
        &mut report,
        tmp_root,
        "failed to canonicalize tmp pipeline sweep root; skipping",
    ) else {
        return Ok(report);
    };

    let Some(live_host_paths) = collect_live_host_paths(pool).await? else {
        tracing::warn!(
            target: "maintenance",
            job = "storage.tmp_pipeline_sweep",
            tmp_root = %tmp_root.display(),
            "host inventory unavailable; skipping tmp pipeline sweep (fail-closed)"
        );
        return Ok(report);
    };

    let Some(entries) = try_or_warn(
        std::fs::read_dir(&canonical_root),
        &mut report,
        &canonical_root,
        "failed to read tmp pipeline sweep root",
    ) else {
        return Ok(report);
    };

    let now = SystemTime::now();
    for entry in entries {
        let Some(entry) = try_or_warn(
            entry,
            &mut report,
            &canonical_root,
            "failed to inspect tmp pipeline sweep entry",
        ) else {
            continue;
        };

        if !entry.file_name().to_str().is_some_and(is_sweep_candidate) {
            report.keep_non_matching += 1;
            continue;
        }

        let Some(file_type) = try_or_warn(
            entry.file_type(),
            &mut report,
            &entry.path(),
            "failed to read tmp pipeline candidate type",
        ) else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }

        let dir = entry.path();
        report.scanned += 1;

        let last_activity = match bounded_recursive_last_activity(&dir) {
            Ok(last_activity) => last_activity,
            Err(errors) => {
                record_preserved(&mut report.preserved, &dir, "activity_query_failed");
                report.errors += errors;
                report.keep_fresh += 1;
                continue;
            }
        };
        if !is_stale(last_activity, now, MIN_AGE) {
            report.keep_fresh += 1;
            record_preserved(&mut report.preserved, &dir, "fresh");
            continue;
        }

        if has_live_host_owner(&dir, &live_host_paths) {
            report.keep_active += 1;
            record_preserved(&mut report.preserved, &dir, "host_owner");
            continue;
        }

        let outcome = remove_orphan_worktree(&dir).await;
        record_removal(
            &dir,
            outcome,
            &mut report.removed,
            &mut report.errors,
            &mut report.preserved,
        );
    }

    Ok(report)
}

/// Newest mtime under `dir`, or the number of entries that could not be read. A tree past the
/// depth or entry limit counts as active now.
fn bounded_recursive_last_activity(dir: &Path) -> std::result::Result<SystemTime, u64> {
    let mut latest = std::fs::symlink_metadata(dir)
        .and_then(|metadata| metadata.modified())
        .map_err(|_| 1u64)?;
    let mut pending = vec![(dir.to_path_buf(), 0)];
    let mut visited_entries = 0;
    let mut errors = 0;

    'walk: while let Some((current_dir, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current_dir) else {
            errors += 1;
            continue;
        };
        for entry in entries {
            visited_entries += 1;
            if visited_entries > MAX_ACTIVITY_WALK_ENTRIES {
                latest = SystemTime::now();
                break 'walk;
            }
            let found = entry.and_then(|entry| {
                let path = entry.path();
                let metadata = std::fs::symlink_metadata(&path)?;
                Ok((path, metadata.is_dir(), metadata.modified()?))
            });
            let Ok((path, is_dir, modified)) = found else {
                errors += 1;
                continue;
            };
            latest = latest.max(modified);
            if is_dir {
                if depth >= MAX_ACTIVITY_WALK_DEPTH {
                    latest = SystemTime::now();
                    break 'walk;
                }
                pending.push((path, depth + 1));
            }
        }
    }

    if errors > 0 { Err(errors) } else { Ok(latest) }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use filetime::{FileTime, set_file_mtime};

    use super::{bounded_recursive_last_activity, is_stale, is_sweep_candidate};

    #[tokio::test]
    async fn runtime_hygiene_daily_maintenance_prunes_old_result_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("runtime");
        let guard = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let mut config = crate::config::Config::default();
        config.agents.push(
            serde_json::from_value(serde_json::json!({
                "id": "registered", "name": "Registered", "provider": "claude",
                "channels": {"claude": {"id": "34", "prompt_file": "prompt.md"}}
            }))
            .unwrap(),
        );
        crate::config_live_reload::install(config);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("dcserver.pid"), "42").unwrap();
        let boot = crate::runtime_layout::boot_id::current_boot_id_at(temp.path()).unwrap();
        let old = SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60);
        let mut paths = Vec::new();
        for name in [
            "self_hosted_deploy/deploy-release-test.log",
            "self_hosted_deploy/deploy-release-test.sh",
            "review_passed/0123456",
            "doctor/startup/41-1.json",
            "doctor/startup/41-1.lock",
            "review_passed/abcdef0",
        ] {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "").unwrap();
            if !name.ends_with("abcdef0") {
                set_mtime(&path, old);
            }
            paths.push(path);
        }
        let locked = root.join("doctor/startup/43-1.lock");
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&locked)
            .unwrap();
        lock.lock().unwrap();
        set_mtime(&locked, old);
        let scans = ["31", "32", "33", "34"].map(|channel| {
            let path = root.join(format!("last_message/claude/{channel}.sweep.json"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "{}").unwrap();
            if channel != "32" {
                set_mtime(&path, old);
            }
            path
        });
        let intake = scans[3].with_file_name("34.txt");
        fs::write(&intake, "1234").unwrap();
        set_mtime(&intake, old);
        let scan_lock = fs::File::create(scans[2].with_extension("json.lock")).unwrap();
        scan_lock.lock().unwrap();
        let current = root.join(format!("doctor/startup/{boot}.json"));
        fs::write(&current, "{}").unwrap();
        set_mtime(&current, old);

        let current_lock = current.with_extension("lock");
        let producer_lock = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&current_lock)
            .unwrap();
        set_mtime(&current_lock, old);

        super::run(None).await.unwrap();

        assert_eq!((current.exists(), current_lock.exists()), (true, true));
        assert!(paths[5].exists() && locked.exists());
        assert!(paths[..5].iter().all(|path| !path.exists()));
        assert_eq!(scans.map(|path| path.exists()), [false, true, true, true]);
        assert_eq!(fs::read_to_string(intake).unwrap(), "1234");
        drop((scan_lock, producer_lock, lock, live, guard));
    }

    #[test]
    fn basename_whitelist_excludes_non_pipeline_tmp_content() {
        for name in [
            "claude-501",
            "__pycache__",
            "4254-mut-state",
            "CookingHeart-pr191-review",
        ] {
            assert!(
                !is_sweep_candidate(name),
                "non-pipeline tmp entry {name:?} must never be a deletion candidate"
            );
        }
        assert!(is_sweep_candidate("adk-impl-4173"));
        assert!(is_sweep_candidate("agentdesk-pr123"));
    }

    #[test]
    fn deep_recent_activity_keeps_an_old_candidate_fresh() {
        let temp = tempfile::tempdir().unwrap();
        let candidate = temp.path().join("adk-candidate");
        let nested = candidate.join("src/deep");
        fs::create_dir_all(&nested).unwrap();
        let active_file = nested.join("active.rs");
        fs::write(&active_file, "recent activity").unwrap();

        let now = SystemTime::now();
        let old = now.checked_sub(Duration::from_secs(2 * 60 * 60)).unwrap();
        let recent = now.checked_sub(Duration::from_secs(60)).unwrap();
        set_mtime(&candidate, old);
        set_mtime(candidate.join("src"), old);
        set_mtime(&nested, old);
        set_mtime(&active_file, recent);

        let last_activity = bounded_recursive_last_activity(&candidate).unwrap();

        assert!(
            !is_stale(last_activity, now, Duration::from_secs(60 * 60)),
            "recent depth-two file activity must prevent stale removal even when directory mtimes are old"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_subtrees_do_not_contribute_activity() {
        let temp = tempfile::tempdir().unwrap();
        let candidate = temp.path().join("adk-candidate");
        let target = temp.path().join("external-target");
        fs::create_dir_all(&candidate).unwrap();
        fs::create_dir_all(&target).unwrap();
        let recent_file = target.join("recent.rs");
        fs::write(&recent_file, "recent activity outside candidate").unwrap();
        symlink(&target, candidate.join("linked-target")).unwrap();

        let now = SystemTime::now();
        let old = now.checked_sub(Duration::from_secs(2 * 60 * 60)).unwrap();
        set_mtime(&candidate, old);
        set_mtime_nofollow(candidate.join("linked-target"), old);
        set_mtime(&recent_file, now);

        let last_activity = bounded_recursive_last_activity(&candidate).unwrap();

        assert!(
            is_stale(last_activity, now, Duration::from_secs(60 * 60)),
            "recent activity below a symlink target must not make the candidate fresh"
        );
    }

    fn set_mtime(path: impl AsRef<Path>, modified: SystemTime) {
        set_file_mtime(path, FileTime::from_system_time(modified)).unwrap();
    }

    #[cfg(unix)]
    fn set_mtime_nofollow(path: impl AsRef<Path>, modified: SystemTime) {
        let modified = FileTime::from_system_time(modified);
        filetime::set_symlink_file_times(path, modified, modified).unwrap();
    }
}
