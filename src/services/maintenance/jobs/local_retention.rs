use std::time::Duration;

pub mod db_retention;
pub mod hang_dump_cleanup {

    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use anyhow::Result;
    pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

    #[derive(Debug, Clone)]
    pub struct Config {
        pub logs_dir: PathBuf,
        pub max_age: Duration,
    }

    impl Config {
        pub fn default_runtime() -> Self {
            let logs_dir = crate::config::runtime_root()
                .map(|root| root.join("logs"))
                .unwrap_or_else(|| PathBuf::from("logs"));
            Self {
                logs_dir,
                max_age: DEFAULT_MAX_AGE,
            }
        }
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct CleanupReport {
        pub scanned_files: u64,
        pub deleted_files: u64,
        pub deleted_bytes: u64,
        pub errors: u64,
    }

    pub async fn run(config: Config) -> Result<()> {
        let report = run_inner(&config)?;
        tracing::info!(
            target: "maintenance",
            job = "storage.hang_dump_cleanup",
            logs_dir = %config.logs_dir.display(),
            scanned = report.scanned_files,
            deleted = report.deleted_files,
            deleted_bytes = report.deleted_bytes,
            errors = report.errors,
            "hang_dump_cleanup completed"
        );
        Ok(())
    }

    pub fn run_inner(config: &Config) -> Result<CleanupReport> {
        let mut report = CleanupReport::default();
        if !config.logs_dir.exists() {
            return Ok(report);
        }

        let cutoff = SystemTime::now()
            .checked_sub(config.max_age)
            .unwrap_or(SystemTime::UNIX_EPOCH);

        let Ok(entries) = std::fs::read_dir(&config.logs_dir) else {
            return Ok(report);
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !is_hang_dump(&path) {
                continue;
            }
            report.scanned_files = report.scanned_files.saturating_add(1);

            let Ok(metadata) = entry.metadata() else {
                report.errors = report.errors.saturating_add(1);
                continue;
            };
            let Ok(modified) = metadata.modified() else {
                report.errors = report.errors.saturating_add(1);
                continue;
            };
            if modified >= cutoff {
                continue;
            }

            let size = metadata.len();
            match crate::runtime_layout::remove_file_if_present(&path) {
                Ok(false) => continue,
                Ok(true) => {
                    report.deleted_files = report.deleted_files.saturating_add(1);
                    report.deleted_bytes = report.deleted_bytes.saturating_add(size);
                }
                Err(error) => {
                    tracing::warn!(
                        target: "maintenance",
                        path = %path.display(),
                        error = %error,
                        "hang_dump_cleanup: failed to delete file"
                    );
                    report.errors = report.errors.saturating_add(1);
                }
            }
        }

        Ok(report)
    }

    fn is_hang_dump(path: &Path) -> bool {
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            return false;
        };
        name.starts_with("adk-hang-") && name.ends_with(".txt")
    }
}
pub mod memento_consolidation;
pub mod target_sweep;
pub mod tmp_pipeline_sweep;
mod runtime_results {
    use crate::services::maintenance::runtime_retention;
    use std::{
        fs::{self, OpenOptions},
        io::{self, ErrorKind},
        path::Path,
        time::SystemTime,
    };

    pub(super) fn sweep(root: &Path, now: SystemTime) {
        let Some(cutoff) = runtime_retention::cutoff(now) else {
            return;
        };
        let runtime = root.join("runtime");
        if !fs::symlink_metadata(&runtime).is_ok_and(|meta| meta.is_dir()) {
            return;
        }
        let deploy = prune(&runtime.join("self_hosted_deploy"), cutoff, |name| {
            name.starts_with("deploy-release-") && (name.ends_with(".sh") || name.ends_with(".log"))
        });
        let review = prune(
            &runtime.join("review_passed"),
            cutoff,
            crate::runtime_layout::is_valid_commit_sha,
        );
        let doctor = runtime.join("doctor");
        let startup = if fs::symlink_metadata(&doctor).is_ok_and(|meta| meta.is_dir())
            && let Ok(current) = crate::runtime_layout::boot_id::current_boot_id_at(root)
        {
            prune(&doctor.join("startup"), cutoff, |name| {
                let Some((stem, suffix)) = name.split_once('.') else {
                    return false;
                };
                matches!(suffix, "json" | "lock" | "boot") && stem != current && is_boot_id(stem)
            })
        } else {
            0
        };
        let checkpoints = last_message_checkpoints(&runtime.join("last_message"));
        tracing::info!(
            deploy,
            review,
            startup,
            checkpoints,
            "runtime result retention completed"
        );
    }
    fn last_message_checkpoints(root: &Path) -> usize {
        let Ok(providers) = fs::read_dir(root) else {
            return 0;
        };
        let (bindings, complete) = crate::services::channel_roles::registered_channel_snapshot();
        providers
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| {
                crate::services::maintenance::checkpoint_retention::prune_stale_checkpoint_files(
                    &entry.path(),
                    runtime_retention::RETENTION,
                    complete.then_some(bindings.as_slice()),
                )
            })
            .sum()
    }

    fn is_boot_id(stem: &str) -> bool {
        stem.split_once('-').is_some_and(|(pid, timestamp)| {
            pid.parse::<u32>().is_ok() && timestamp.parse::<u64>().is_ok()
        })
    }

    fn prune(dir: &Path, cutoff: SystemTime, accepts: impl Fn(&str) -> bool) -> usize {
        let entries = fs::symlink_metadata(dir).and_then(|meta| {
            if meta.is_dir() {
                fs::read_dir(dir).map(Some)
            } else {
                Ok(None)
            }
        });
        let entries = match entries {
            Ok(Some(entries)) => entries,
            Ok(None) => return 0,
            Err(error) if error.kind() == ErrorKind::NotFound => return 0,
            Err(error) => {
                tracing::warn!(dir = %dir.display(), %error, "runtime result retention listing failed");
                return 0;
            }
        };
        let mut removed = 0;
        for entry in entries {
            let result = entry.and_then(|entry| {
                if entry.file_name().to_str().is_some_and(&accepts) {
                    remove_expired(&entry.path(), cutoff)
                } else {
                    Ok(false)
                }
            });
            match result {
                Ok(true) => removed += 1,
                Ok(false) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(dir = %dir.display(), %error, "runtime result removal failed")
                }
            }
        }
        removed
    }

    fn remove_expired(path: &Path, cutoff: SystemTime) -> io::Result<bool> {
        if !runtime_retention::regular_file_expired(path, cutoff) {
            return Ok(false);
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(false),
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
        let locked = same_file::Handle::from_file(file)?;
        let current = same_file::Handle::from_file(options.open(path)?)?;
        if locked != current || !runtime_retention::regular_file_expired(path, cutoff) {
            return Ok(false);
        }
        crate::runtime_layout::remove_file_if_present(path)
    }
}

pub mod worktree_orphan_sweep;
pub const STORAGE_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
