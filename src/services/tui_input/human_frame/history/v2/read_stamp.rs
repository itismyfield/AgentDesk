use super::*;
use crate::services::process_boot::{Gauge, cache};
use crate::services::tui_o::shadow::capture::{Fingerprint, stat};
use std::io::Read;
use std::time::{Duration, SystemTime};

/// A later write lands at least this far past a settled time, so no clock tick repeats a stamp.
const SETTLED: Duration = Duration::from_secs(2);

struct Kept {
    digest: blake3::Hash,
    head: Option<journal::Head>,
    present: bool,
    state: Snapshot,
    /// The read descriptor's stamp, kept only once both of its times had settled.
    stamp: Option<Fingerprint>,
}

#[derive(Default)]
pub(super) struct Cache {
    kept: Option<Kept>,
    editing: bool,
    gauge: Gauge<{ cache::READ_STAMP }>,
    snapshot: Gauge<{ cache::SNAPSHOT }>,
    /// History reads and registration results computed through this cache, for the cost tests.
    #[cfg(test)]
    pub(super) reads: usize,
}

impl Cache {
    pub(super) fn digest(&self) -> Option<blake3::Hash> {
        self.kept.as_ref().map(|kept| kept.digest)
    }

    pub(super) fn state(&self) -> Option<&Snapshot> {
        self.kept.as_ref().map(|kept| &kept.state)
    }

    pub(super) fn state_mut(&mut self) -> Option<&mut Snapshot> {
        self.editing = true;
        self.kept.as_mut().map(|kept| &mut kept.state)
    }

    fn replace(&mut self, digest: blake3::Hash, decoded: migration::Decoded) {
        self.kept = Some(Kept {
            digest,
            head: None,
            present: true,
            state: decoded.into_snapshot(),
            stamp: None,
        });
    }

    fn install_journal(
        &mut self,
        path: &Path,
        digest: blake3::Hash,
        head: journal::Head,
    ) -> Result<(), String> {
        if let Some(mut kept) = self.kept.take()
            && let Some(old) = &kept.head
        {
            if let Err(error) = head.refresh(path, old, &mut kept.state) {
                self.clear();
                return Err(error);
            }
            kept.head = Some(head);
            kept.digest = digest;
            kept.stamp = None;
            self.kept = Some(kept);
        } else {
            self.kept = Some(Kept {
                state: head.load(path)?,
                head: Some(head),
                digest,
                stamp: None,
                present: true,
            });
        }
        Ok(())
    }

    pub(super) fn clear(&mut self) {
        self.kept = None;
        self.editing = false;
        self.measure();
    }

    pub(super) fn reap_orphans(&self, path: &Path) {
        #[cfg(unix)]
        if !publication_flushed(path) {
            return;
        }
        if let Some(head) = self.kept.as_ref().and_then(|kept| kept.head.as_ref()) {
            head.reap_orphans(path);
        }
    }

    pub(super) fn refresh_reader(&mut self, path: &Path) -> Result<bool, String> {
        let refresh =
            |cache: &mut Self| cache.load(path, SystemTime::now(), fstat, true, |_| Ok(()));
        refresh(self).or_else(|_| refresh(self))
    }

    /// Reports the kept bytes, derived views and snapshot rows to the process memory samples.
    pub(super) fn measure(&self) {
        self.measure_read_stamp();
        self.measure_snapshot();
    }

    fn measure_read_stamp(&self) {
        self.gauge.set(usize::from(self.kept.is_some()), 0);
    }

    fn measure_snapshot(&self) {
        let Some(kept) = &self.kept else {
            self.snapshot.set(0, 0);
            return;
        };
        let state = &kept.state;
        self.snapshot.set(
            state.live.len() + state.planned.len() + state.passive.len(),
            size_of_val(state.live.as_slice())
                + size_of_val(state.planned.as_slice())
                + size_of_val(state.passive.as_slice()),
        );
    }

    fn published(&mut self, head: journal::Head, digest: blake3::Hash) -> Result<(), String> {
        let kept = self.kept.as_mut().ok_or("history cache disappeared")?;
        kept.head = Some(head);
        kept.digest = digest;
        kept.stamp = None;
        kept.present = true;
        self.editing = false;
        self.measure();
        Ok(())
    }

    /// Holds the file's current V2 history afterwards, reading it unless the kept stamp still
    /// names the path. The caller holds the history lock; `stat` stamps the file it was read from.
    pub(super) fn refresh(
        &mut self,
        path: &Path,
        now: SystemTime,
        stat: impl FnMut(&std::fs::File) -> std::io::Result<Fingerprint>,
    ) -> Result<(), String> {
        self.load(path, now, stat, false, |_| Ok(())).map(|_| ())
    }

    fn load(
        &mut self,
        path: &Path,
        now: SystemTime,
        stat: impl FnMut(&std::fs::File) -> std::io::Result<Fingerprint>,
        missing_is_empty: bool,
        check: impl FnOnce(&blake3::Hash) -> Result<(), String>,
    ) -> Result<bool, String> {
        if self.editing {
            self.clear();
        }
        let stamp = self.kept.as_ref().and_then(|kept| kept.stamp.as_ref());
        if let Some(stamp) = stamp
            && stat::path(path)
                .is_ok_and(|meta| Fingerprint::of(&meta).ok().as_ref() == Some(stamp))
        {
            check(&self.digest().ok_or("history cache missing")?)?;
            return Ok(true);
        }
        #[cfg(test)]
        {
            self.reads += 1;
        }
        let (raw, stamp, present) = match read(path, now, stat) {
            Ok((raw, stamp)) => (raw, stamp, true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && missing_is_empty => {
                (migration::MISSING.to_owned(), None, false)
            }
            Err(e) => return Err(e.to_string()),
        };
        let digest = blake3::hash(raw.as_bytes());
        check(&digest)?;
        if self.digest() != Some(digest) {
            if let Some(head) = journal::Head::decode(&raw)? {
                self.install_journal(path, digest, head)?;
            } else {
                self.replace(digest, migration::decode(&raw)?);
            }
            self.measure();
        }
        if let Some(kept) = &mut self.kept {
            kept.stamp = stamp;
            kept.present = present;
        }
        Ok(present)
    }
}

fn publication_flushed(path: &Path) -> bool {
    use crate::services::discord::runtime_store::{
        AtomicWriteContext,
        durable_publish::{FlushStatus, retry_published_status},
    };
    retry_published_status(path, AtomicWriteContext::new("injected_frames_v2"))
        == FlushStatus::Flushed
}

impl Registry {
    pub(super) fn commit_journal(
        &self,
        cache: &mut Cache,
        pending: &mut PendingPublication,
        keyless: bool,
    ) -> Result<bool, String> {
        use crate::services::discord::runtime_store::{
            AtomicWriteContext,
            durable_publish::{FlushStatus, critical_publish_status},
        };
        let Some(kept) = cache.kept.as_mut() else {
            return Err("history cache missing".into());
        };
        if !kept.present
            && kept.state.live.is_empty()
            && kept.state.planned.is_empty()
            && kept.state.passive.is_empty()
        {
            cache.editing = false;
            return Ok(false);
        }
        let old = kept.digest;
        let staged = journal::Head::stage(&self.path, kept.head.as_ref(), &mut kept.state)
            .and_then(|stage| {
                stage
                    .map(|stage| Ok((stage.head.encoded()?, stage)))
                    .transpose()
            });
        let (raw, stage) = match staged {
            Ok(Some(value)) => value,
            Ok(None) => {
                cache.editing = false;
                cache.measure();
                return Ok(false);
            }
            Err(error) => {
                cache.clear();
                return Err(error);
            }
        };
        let candidate = blake3::hash(raw.as_bytes());
        #[cfg(windows)]
        let previous_generation = !stage.retired.is_empty();
        let publish = || {
            critical_publish_status(
                &self.path,
                &raw,
                AtomicWriteContext::new("injected_frames_v2"),
            )
        };
        #[cfg(windows)]
        let published = if keyless {
            crate::services::discord::runtime_store::durable_publish::publish_keyless_history(
                &self.path, &raw,
            )
        } else {
            publish()
        };
        #[cfg(not(windows))]
        let published = publish();
        if published.as_ref().is_ok_and(|status| {
            *status == FlushStatus::Flushed || keyless && *status == FlushStatus::UnflushedPlatform
        }) {
            cache.published(stage.head, candidate)?;
            #[cfg(not(windows))]
            if published == Ok(FlushStatus::Flushed) {
                journal::retire_files(stage.retired);
            }
            #[cfg(windows)]
            if keyless {
                journal::retire_files(stage.retired);
                if previous_generation {
                    cache.reap_orphans(&self.path);
                }
            }
            return Ok(true);
        }
        cache.clear();
        if published.is_ok() {
            *pending = Some((old, candidate));
        }
        Err(PUBLICATION_UNCONFIRMED.into())
    }

    pub(super) fn refresh_transaction_cache(
        &self,
        cache: &mut Cache,
        pending: &mut PendingPublication,
        unconfirmed: &str,
    ) -> Result<bool, String> {
        cache.load(&self.path, SystemTime::now(), fstat, true, |digest| {
            if let Some((old, candidate)) = pending.as_ref() {
                if digest == candidate {
                    if !publication_flushed(&self.path) {
                        return Err(unconfirmed.into());
                    }
                } else if digest != old {
                    return Err(
                        "history changed after an unconfirmed publication; preserve both".into(),
                    );
                }
                *pending = None;
            }
            Ok(())
        })
    }
}

/// The stamp of an open history file.
pub(super) fn fstat(file: &std::fs::File) -> std::io::Result<Fingerprint> {
    Fingerprint::of(&stat::file(file)?)
}

/// The file's bytes and the stamp of the descriptor they came from: no stamp when it could not be
/// taken or changed during the read, or while a time is too fresh to tell a rewrite apart.
fn read(
    path: &Path,
    now: SystemTime,
    mut stat: impl FnMut(&std::fs::File) -> std::io::Result<Fingerprint>,
) -> std::io::Result<(String, Option<Fingerprint>)> {
    let mut file = std::fs::File::open(path)?;
    let before = stat(&file).ok();
    let mut raw = String::new();
    file.read_to_string(&mut raw)?;
    let after = stat(&file).ok();
    let stamp = after.filter(|after| before.as_ref() == Some(after) && settled(after, now));
    Ok((raw, stamp))
}

/// Only Unix stamps carry the inode and change time that tell a rewrite with a restored mtime
/// apart, so other platforms always read.
fn settled(stamp: &Fingerprint, now: SystemTime) -> bool {
    let change = u64::try_from(stamp.change.0)
        .ok()
        .zip(u32::try_from(stamp.change.1).ok())
        .and_then(|(secs, nanos)| SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs, nanos)));
    cfg!(unix)
        && [Some(stamp.modified), change].into_iter().all(|at| {
            at.and_then(|at| at.checked_add(SETTLED))
                .is_some_and(|at| at <= now)
        })
}

#[cfg(all(test, unix))]
#[path = "read_stamp_tests.rs"]
pub(super) mod tests;
