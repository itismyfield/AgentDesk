use std::time::Duration;

pub mod db_retention;
pub mod hang_dump_cleanup {

    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use anyhow::Result;

    const MAX_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

    pub async fn run() -> Result<()> {
        let logs_dir = crate::config::runtime_root()
            .map(|root| root.join("logs"))
            .unwrap_or_else(|| PathBuf::from("logs"));
        let (mut scanned, mut deleted, mut deleted_bytes, mut errors) = (0u64, 0u64, 0u64, 0u64);
        for entry in std::fs::read_dir(&logs_dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if !is_hang_dump(&path) {
                continue;
            }
            scanned += 1;
            let found = entry
                .metadata()
                .and_then(|metadata| Ok((metadata.len(), metadata.modified()?)));
            let Ok((size, modified)) = found else {
                errors += 1;
                continue;
            };
            if !modified.elapsed().is_ok_and(|age| age > MAX_AGE) {
                continue;
            }
            match crate::runtime_layout::remove_file_if_present(&path) {
                Ok(false) => {}
                Ok(true) => {
                    deleted += 1;
                    deleted_bytes += size;
                }
                Err(error) => {
                    tracing::warn!(
                        target: "maintenance",
                        path = %path.display(),
                        error = %error,
                        "hang_dump_cleanup: failed to delete file"
                    );
                    errors += 1;
                }
            }
        }
        tracing::info!(
            target: "maintenance",
            job = "storage.hang_dump_cleanup",
            logs_dir = %logs_dir.display(),
            scanned,
            deleted,
            deleted_bytes,
            errors,
            "hang_dump_cleanup completed"
        );
        Ok(())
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
        if let Err(error) = crate::services::tui_o::store::agy_delivery::purge_done(root, now) {
            tracing::warn!(?error, "delivery archive retention held");
        }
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
        let private = crate::runtime_layout::checked_private_images_dir(root)
            .map_or(0, |dir| prune(&dir, cutoff, |_| true));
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
            private,
            startup,
            checkpoints,
            "runtime result retention completed"
        );
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn an_old_archived_reply_expires_but_live_and_pending_clear_records_remain() {
            use crate::services::tui_o::store::agy_delivery::{
                Journal, TurnKey, TurnLease, finish_clear,
            };
            use std::{num::NonZeroU64, time::Duration};
            use uuid::Uuid;
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let make = |n| {
                let key = TurnKey {
                    destination: NonZeroU64::new(7).unwrap(),
                    id: NonZeroU64::new(n).unwrap(),
                    nonce: Uuid::new_v4(),
                };
                let lease = TurnLease {
                    key,
                    revision: NonZeroU64::new(1).unwrap(),
                };
                let execution = Uuid::new_v4();
                drop(
                    Journal::live_for(
                        root,
                        lease,
                        (execution, &[], None),
                        None,
                        Some("antigravity"),
                    )
                    .unwrap(),
                );
                (lease, execution)
            };
            let _live = make(20);
            let (clearing, a) = make(21);
            assert!(Journal::close_cleared(root, clearing, a, false).unwrap());
            let (archived, b) = make(22);
            assert!(Journal::close_cleared(root, archived, b, false).unwrap());
            finish_clear(root, "antigravity", archived, b).unwrap();
            let dir = root.join("o_store/7/agy-delivery/antigravity");
            let done = dir.join("done/22.json");
            let now = SystemTime::now();
            sweep(root, now);
            assert!(done.is_file());
            #[cfg(unix)]
            std::os::unix::fs::symlink(dir.join("20.json"), dir.join("done/23.json")).unwrap();
            sweep(root, now + Duration::from_secs(31 * 86400));
            assert!(!done.exists());
            assert!(dir.join("20.json").is_file());
            assert!(dir.join("21.json").is_file());
            #[cfg(unix)]
            assert!(dir.join("done/23.json").is_symlink());
            assert!(!dir.join("22.lock").exists());
            assert!(dir.join("20.lock").is_file());
        }

        #[test]
        fn expiry_keeps_replies_a_connection_can_still_replay_and_skips_damaged_records() {
            use crate::services::tui_o::store::agy_delivery::{
                Journal, TurnKey, TurnLease, archived_clear, finish_clear,
            };
            use std::{num::NonZeroU64, time::Duration};
            use uuid::Uuid;
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let later = SystemTime::now() + Duration::from_secs(31 * 86400);
            let mut relays = Vec::new();
            for (channel, provider) in [(7, "claude"), (8, "codex"), (9, "antigravity")] {
                let channel_id = NonZeroU64::new(channel).unwrap();
                let execution = Uuid::new_v4();
                let relay = root.join("ar").join(execution.simple().to_string());
                fs::create_dir_all(&relay).unwrap();
                let key = TurnKey::autonomous(channel_id, execution, 5);
                let plain = TurnKey {
                    destination: channel_id,
                    id: NonZeroU64::new(22).unwrap(),
                    nonce: Uuid::new_v4(),
                };
                for (key, execution) in [(key, execution), (plain, Uuid::new_v4())] {
                    let lease = TurnLease {
                        key,
                        revision: NonZeroU64::MIN,
                    };
                    let source = (execution, &[][..], None);
                    drop(Journal::live_for(root, lease, source, None, Some(provider)).unwrap());
                    assert!(Journal::close_cleared(root, lease, execution, false).unwrap());
                    finish_clear(root, provider, lease, execution).unwrap();
                }
                let done = root.join(format!("o_store/{channel}/agy-delivery/{provider}/done"));
                for damaged in 1..20 {
                    let path = done.join(format!("{damaged}.json"));
                    fs::write(path, b"{").unwrap();
                }
                relays.push((channel, key, relay, done));
            }
            sweep(root, later);
            for (channel, key, relay, done) in &relays {
                let record = done.join(format!("{}.json", key.id));
                assert!(record.is_file(), "{channel}");
                assert!(archived_clear(root, *key).unwrap(), "{channel}");
                assert!(!done.join("22.json").exists(), "{channel}");
                assert!(done.join("1.json").is_file(), "{channel}");
                fs::remove_dir(relay).unwrap();
            }
            sweep(root, later);
            for (channel, key, _, done) in &relays {
                let record = done.join(format!("{}.json", key.id));
                assert!(!record.exists(), "{channel}");
                assert!(!archived_clear(root, *key).unwrap(), "{channel}");
            }
        }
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
