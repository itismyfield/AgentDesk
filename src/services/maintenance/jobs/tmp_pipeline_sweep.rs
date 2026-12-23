use crate::services::git::worktree_cleanup::{PreservedCounts, record_preserved};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Result;

use super::runtime_results;
use super::worktree_orphan_sweep::{
    collect_live_host_paths, has_live_host_owner, remove_orphan_worktree,
};

const APPROVED_NAME_PREFIXES: &[&str] = &["adk-", "agentdesk-"];
const DEFAULT_MIN_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
const MINIMUM_MIN_AGE: Duration = Duration::from_secs(60 * 60);
const MAX_ACTIVITY_WALK_DEPTH: usize = 8;
const MAX_ACTIVITY_WALK_ENTRIES: usize = 1_024;

#[derive(Debug, Clone)]
pub struct Config {
    pub tmp_root: PathBuf,
    pub name_prefixes: Vec<String>,
    pub min_age: Duration,
    pub dry_run: bool,
}

impl Config {
    pub fn default_runtime() -> Self {
        Self {
            tmp_root: std::env::temp_dir(),
            name_prefixes: APPROVED_NAME_PREFIXES
                .iter()
                .map(|prefix| (*prefix).to_string())
                .collect(),
            min_age: DEFAULT_MIN_AGE,
            dry_run: false,
        }
    }
}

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
pub(crate) fn is_sweep_candidate(basename: &str, prefixes: &[String]) -> bool {
    APPROVED_NAME_PREFIXES.iter().any(|approved| {
        prefixes.iter().any(|configured| configured == approved) && basename.starts_with(approved)
    })
}
pub(crate) fn is_stale(last_activity: SystemTime, now: SystemTime, min_age: Duration) -> bool {
    now.duration_since(last_activity)
        .map(|age| age > min_age)
        .unwrap_or(false)
}
pub(crate) fn tmp_root_within_allowed_base(canonical_root: &Path, canonical_base: &Path) -> bool {
    canonical_root.starts_with(canonical_base)
}

fn effective_min_age(configured_min_age: Duration) -> Duration {
    configured_min_age.max(MINIMUM_MIN_AGE)
}
pub(crate) fn should_remove(candidate: bool, stale: bool, has_live_owner: bool) -> bool {
    candidate && stale && !has_live_owner
}

pub async fn run(config: Config, pool: Option<&sqlx::PgPool>) -> Result<()> {
    let dry_run = config.dry_run;
    tokio::task::spawn_blocking(move || {
        if !dry_run && let Some(root) = crate::config::runtime_root() {
            runtime_results::sweep(&root, SystemTime::now());
        }
    })
    .await?;
    let report = run_inner(&config, pool).await?;
    tracing::info!(
        target: "maintenance",
        job = "storage.tmp_pipeline_sweep",
        tmp_root = %config.tmp_root.display(),
        scanned = report.scanned,
        keep_active = report.keep_active,
        keep_fresh = report.keep_fresh,
        keep_non_matching = report.keep_non_matching,
        removed = report.removed,
        errors = report.errors,
        preserved = ?report.preserved,
        dry_run = config.dry_run,
        "tmp_pipeline_sweep completed"
    );
    Ok(())
}

async fn run_inner(config: &Config, pool: Option<&sqlx::PgPool>) -> Result<SweepReport> {
    let mut report = SweepReport::default();

    let canonical_base = match std::fs::canonicalize(std::env::temp_dir()) {
        Ok(path) => path,
        Err(error) => {
            tracing::warn!(
                target: "maintenance",
                job = "storage.tmp_pipeline_sweep",
                allowed_tmp_base = ?std::env::temp_dir(),
                error = %error,
                "failed to canonicalize approved tmp pipeline sweep base; skipping"
            );
            report.errors = report.errors.saturating_add(1);
            return Ok(report);
        }
    };
    let canonical_root = match std::fs::canonicalize(&config.tmp_root) {
        Ok(path) => path,
        Err(error) => {
            tracing::warn!(
                target: "maintenance",
                job = "storage.tmp_pipeline_sweep",
                tmp_root = %config.tmp_root.display(),
                error = %error,
                "failed to canonicalize tmp pipeline sweep root; skipping"
            );
            report.errors = report.errors.saturating_add(1);
            return Ok(report);
        }
    };
    if !tmp_root_within_allowed_base(&canonical_root, &canonical_base) {
        tracing::warn!(
            target: "maintenance",
            job = "storage.tmp_pipeline_sweep",
            tmp_root = %config.tmp_root.display(),
            canonical_tmp_root = %canonical_root.display(),
            allowed_tmp_base = %canonical_base.display(),
            "tmp pipeline sweep root is outside the approved base; skipping"
        );
        return Ok(report);
    }

    let Some(live_host_paths) = collect_live_host_paths(pool).await? else {
        tracing::warn!(
            target: "maintenance",
            job = "storage.tmp_pipeline_sweep",
            tmp_root = %config.tmp_root.display(),
            "host inventory unavailable; skipping tmp pipeline sweep (fail-closed)"
        );
        return Ok(report);
    };

    let entries = match std::fs::read_dir(&canonical_root) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(
                target: "maintenance",
                job = "storage.tmp_pipeline_sweep",
                tmp_root = %canonical_root.display(),
                error = %error,
                "failed to read tmp pipeline sweep root"
            );
            report.errors = report.errors.saturating_add(1);
            return Ok(report);
        }
    };

    let now = SystemTime::now();
    let min_age = effective_min_age(config.min_age);
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                tracing::warn!(
                    target: "maintenance",
                    job = "storage.tmp_pipeline_sweep",
                    error = %error,
                    "failed to inspect tmp pipeline sweep entry"
                );
                report.errors = report.errors.saturating_add(1);
                continue;
            }
        };

        let basename = entry.file_name();
        let Some(basename) = basename.to_str() else {
            report.keep_non_matching = report.keep_non_matching.saturating_add(1);
            continue;
        };
        if !is_sweep_candidate(basename, &config.name_prefixes) {
            report.keep_non_matching = report.keep_non_matching.saturating_add(1);
            continue;
        }

        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                tracing::warn!(
                    target: "maintenance",
                    job = "storage.tmp_pipeline_sweep",
                    path = %entry.path().display(),
                    error = %error,
                    "failed to read tmp pipeline candidate type"
                );
                report.errors = report.errors.saturating_add(1);
                continue;
            }
        };
        if !file_type.is_dir() {
            continue;
        }

        let dir = entry.path();
        report.scanned = report.scanned.saturating_add(1);

        let activity = match bounded_recursive_last_activity(&dir) {
            Ok(activity) => activity,
            Err(_) => {
                record_preserved(&mut report.preserved, &dir, "activity_query_failed");
                report.errors += 1;
                continue;
            }
        };
        if activity.traversal_errors > 0 {
            record_preserved(&mut report.preserved, &dir, "activity_query_failed");
            report.errors += activity.traversal_errors;
            report.keep_fresh += 1;
            continue;
        }
        let stale = is_stale(activity.last_activity, now, min_age);
        if !stale {
            report.keep_fresh = report.keep_fresh.saturating_add(1);
            record_preserved(&mut report.preserved, &dir, "fresh");
            continue;
        }

        let has_owner = has_live_host_owner(&dir, &live_host_paths);
        if !should_remove(true, stale, has_owner) {
            report.keep_active = report.keep_active.saturating_add(1);
            record_preserved(&mut report.preserved, &dir, "host_owner");
            continue;
        }

        if config.dry_run {
            record_preserved(&mut report.preserved, &dir, "dry_run");
            continue;
        }

        match remove_orphan_worktree(&dir).await {
            Ok(Ok(())) => report.removed += 1,
            Ok(Err(reason)) => {
                *report.preserved.entry(reason).or_default() += 1;
                report.errors += u64::from(reason.ends_with("_remove_failed"));
            }
            Err(_) => {
                record_preserved(&mut report.preserved, &dir, "worker_failed");
                report.errors += 1;
            }
        }
    }

    Ok(report)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActivityWalk {
    last_activity: SystemTime,
    traversal_errors: u64,
}
fn is_real_directory(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_dir()
}
fn bounded_recursive_last_activity(dir: &Path) -> std::io::Result<ActivityWalk> {
    bounded_recursive_last_activity_with_limits(
        dir,
        MAX_ACTIVITY_WALK_DEPTH,
        MAX_ACTIVITY_WALK_ENTRIES,
    )
}

fn bounded_recursive_last_activity_with_limits(
    dir: &Path,
    max_depth: usize,
    max_entries: usize,
) -> std::io::Result<ActivityWalk> {
    bounded_recursive_last_activity_with_probe(dir, max_depth, max_entries, |_, _| true)
}

fn bounded_recursive_last_activity_with_probe(
    dir: &Path,
    max_depth: usize,
    max_entries: usize,
    may_remove: impl Fn(&Path, &std::fs::Metadata) -> bool,
) -> std::io::Result<ActivityWalk> {
    let mut latest = std::fs::symlink_metadata(dir)?.modified()?;
    let mut pending = vec![(dir.to_path_buf(), 0usize)];
    let mut visited_entries = 0usize;
    let mut traversal_errors = 0u64;

    while let Some((current_dir, depth)) = pending.pop() {
        let entries = match std::fs::read_dir(&current_dir) {
            Ok(entries) => entries,
            Err(_) => {
                latest = SystemTime::now();
                traversal_errors = traversal_errors.saturating_add(1);
                continue;
            }
        };

        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    latest = SystemTime::now();
                    traversal_errors = traversal_errors.saturating_add(1);
                    continue;
                }
            };
            visited_entries = visited_entries.saturating_add(1);
            if visited_entries > max_entries {
                return Ok(ActivityWalk {
                    last_activity: SystemTime::now(),
                    traversal_errors,
                });
            }

            let metadata = match std::fs::symlink_metadata(entry.path()) {
                Ok(metadata) => metadata,
                Err(_) => {
                    latest = SystemTime::now();
                    traversal_errors = traversal_errors.saturating_add(1);
                    continue;
                }
            };
            if !may_remove(&entry.path(), &metadata) {
                return Ok(ActivityWalk {
                    last_activity: SystemTime::now(),
                    traversal_errors,
                });
            }
            let modified = match metadata.modified() {
                Ok(modified) => modified,
                Err(_) => {
                    latest = SystemTime::now();
                    traversal_errors = traversal_errors.saturating_add(1);
                    continue;
                }
            };
            if modified > latest {
                latest = modified;
            }
            if is_real_directory(&metadata) {
                if depth >= max_depth {
                    return Ok(ActivityWalk {
                        last_activity: SystemTime::now(),
                        traversal_errors,
                    });
                }
                pending.push((entry.path(), depth + 1));
            }
        }
    }

    Ok(ActivityWalk {
        last_activity: latest,
        traversal_errors,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use filetime::{FileTime, set_file_mtime};

    use super::{
        APPROVED_NAME_PREFIXES, bounded_recursive_last_activity, is_stale, is_sweep_candidate,
        tmp_root_within_allowed_base,
    };

    #[tokio::test]
    async fn runtime_hygiene_daily_maintenance_prunes_old_result_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("runtime");
        let guard = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let mut config = crate::config::Config::default();
        config.agents.push(serde_json::from_value(serde_json::json!({
            "id": "registered", "name": "Registered", "provider": "claude",
            "channels": {"claude": {"id": "34", "prompt_file": "prompt.md"}}
        })).unwrap());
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
        let intakes = ["31", "34"].map(|channel| {
            let path = root.join(format!("last_message/claude/{channel}.txt"));
            fs::write(&path, "1234").unwrap();
            set_mtime(&path, old);
            path
        });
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

        super::run(
            super::Config {
                tmp_root: temp.path().into(),
                ..super::Config::default_runtime()
            },
            None,
        )
        .await
        .unwrap();

        assert_eq!((current.exists(), current_lock.exists()), (true, true));
        assert!(paths[5].exists() && locked.exists());
        assert!(paths[..5].iter().all(|path| !path.exists()));
        assert_eq!(scans.map(|path| path.exists()), [false, true, true, true]);
        assert!(!intakes[0].exists());
        assert_eq!(fs::read_to_string(&intakes[1]).unwrap(), "1234");
        drop((scan_lock, producer_lock, lock, live, guard));
    }

    fn prefixes() -> Vec<String> {
        APPROVED_NAME_PREFIXES
            .iter()
            .map(|prefix| (*prefix).to_string())
            .collect()
    }

    #[test]
    fn basename_whitelist_excludes_non_pipeline_tmp_content() {
        let prefixes = prefixes();

        for name in [
            "claude-501",
            "__pycache__",
            "4254-mut-state",
            "CookingHeart-pr191-review",
        ] {
            assert!(
                !is_sweep_candidate(name, &prefixes),
                "non-pipeline tmp entry {name:?} must never be a deletion candidate"
            );
        }
        assert!(is_sweep_candidate("adk-impl-4173", &prefixes));
        assert!(is_sweep_candidate("agentdesk-pr123", &prefixes));
    }

    #[test]
    fn canonical_tmp_root_must_stay_within_approved_base() {
        let base = Path::new("/private/tmp");

        assert!(tmp_root_within_allowed_base(base, base));
        assert!(tmp_root_within_allowed_base(
            Path::new("/private/tmp/adk-impl-4173"),
            base
        ));
        assert!(!tmp_root_within_allowed_base(Path::new("/var/tmp"), base));
        assert!(!tmp_root_within_allowed_base(Path::new("/"), base));
        assert!(!tmp_root_within_allowed_base(
            Path::new("/private/tmpfoo"),
            base
        ));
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

        let activity = bounded_recursive_last_activity(&candidate).unwrap();

        assert!(
            !is_stale(activity.last_activity, now, Duration::from_secs(60 * 60)),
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

        let activity = bounded_recursive_last_activity(&candidate).unwrap();

        assert!(
            is_stale(activity.last_activity, now, Duration::from_secs(60 * 60)),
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
