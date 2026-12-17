use super::*;
use crate::services::process_boot::{Gauge, cache};
use crate::services::tui_o::shadow::capture::Fingerprint;
use std::io::Read;
use std::time::{Duration, SystemTime};

/// A later write lands at least this far past a settled time, so no clock tick repeats a stamp.
const SETTLED: Duration = Duration::from_secs(2);

struct Kept {
    digest: blake3::Hash,
    head: Option<journal::Head>,
    present: bool,
    state: Snapshot,
    #[cfg(all(unix, any(test, feature = "test-support")))]
    revision: u64,
    /// The read descriptor's stamp, kept only once both of its times had settled.
    stamp: Option<Fingerprint>,
}

#[derive(Default)]
pub(super) struct Cache {
    kept: Option<Kept>,
    editing: bool,
    /// Native evidence results and channel revisions, kept across writes to other channels.
    #[cfg(unix)]
    views: super::channel_views::Views,
    gauge: Gauge<{ cache::READ_STAMP }>,
    snapshot: Gauge<{ cache::SNAPSHOT }>,
    /// History reads and registration results computed through this cache, for the cost tests.
    #[cfg(test)]
    pub(super) reads: usize,
    #[cfg(test)]
    pub(super) derived: usize,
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
            #[cfg(all(unix, any(test, feature = "test-support")))]
            revision: next_revision(),
            stamp: None,
        });
        #[cfg(unix)]
        self.views.invalidate();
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
            #[cfg(all(unix, any(test, feature = "test-support")))]
            {
                kept.revision = next_revision();
            }
            self.kept = Some(kept);
        } else {
            self.kept = Some(Kept {
                state: head.load(path)?,
                head: Some(head),
                digest,
                stamp: None,
                present: true,
                #[cfg(all(unix, any(test, feature = "test-support")))]
                revision: next_revision(),
            });
            #[cfg(unix)]
            self.views.invalidate();
        }
        Ok(())
    }

    pub(super) fn clear(&mut self) {
        self.kept = None;
        self.editing = false;
        #[cfg(unix)]
        self.views.invalidate();
        self.measure();
    }

    pub(super) fn reap_orphans(&self, path: &Path) {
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
        #[cfg(unix)]
        let (views, view_bytes) = self.views.usage();
        #[cfg(not(unix))]
        let (views, view_bytes) = (0, 0);
        self.gauge
            .set(usize::from(self.kept.is_some()) + views, view_bytes);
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
        #[cfg(all(unix, any(test, feature = "test-support")))]
        {
            kept.revision = next_revision();
        }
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
            && std::fs::metadata(path)
                .is_ok_and(|meta| Fingerprint::of(&meta).ok().as_ref() == Some(stamp))
        {
            check(&self.digest().ok_or("history cache missing")?)?;
            return Ok(true);
        }
        #[cfg(test)]
        {
            self.reads += 1;
        }
        #[cfg(all(any(test, feature = "test-support"), unix))]
        super::native_support::note_read(path);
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
                #[cfg(unix)]
                self.note_confirmed();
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
        use crate::services::discord::runtime_store::{
            AtomicWriteContext,
            durable_publish::{FlushStatus, retry_published_status},
        };
        cache.load(&self.path, SystemTime::now(), fstat, true, |digest| {
            if let Some((old, candidate)) = pending.as_ref() {
                if digest == candidate {
                    let context = AtomicWriteContext::new("injected_frames_v2");
                    if retry_published_status(&self.path, context) != FlushStatus::Flushed {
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

#[cfg(unix)]
pub(super) fn next_revision() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The stamp of an open history file.
pub(super) fn fstat(file: &std::fs::File) -> std::io::Result<Fingerprint> {
    Fingerprint::of(&file.metadata()?)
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

#[cfg(unix)]
impl Cache {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn revision(&self) -> Result<u64, String> {
        self.kept
            .as_ref()
            .map(|kept| kept.revision)
            .ok_or("history cache missing".into())
    }

    /// The revision of `channel`'s classification, unchanged by writes to other channels.
    pub(super) fn channel_revision(&mut self, channel: u64) -> Result<u64, String> {
        self.with_views(|views, state| views.revision(state, channel))
    }

    pub(super) fn quiet_channel_revision(&mut self, channel: u64) -> Result<Option<u64>, String> {
        self.with_views(|views, state| views.quiet_revision(state, channel))
    }

    pub(super) fn has_open_barrier(&mut self, channel: u64) -> Result<bool, String> {
        self.with_views(|views, state| views.has_open_barrier(state, channel))
    }

    pub(super) fn evidence(
        &mut self,
        classify: bool,
        channel: Option<u64>,
    ) -> Result<Vec<native::Shared>, String> {
        let kept = self.kept.as_mut().ok_or("history cache missing")?;
        let rebuild = !self.views.is_indexed();
        let result = self.views.evidence(&mut kept.state, classify, channel, || {
            #[cfg(test)]
            {
                self.derived += 1;
            }
        });
        self.measure_views(rebuild);
        result
    }

    fn with_views<T>(
        &mut self,
        apply: impl FnOnce(&mut super::channel_views::Views, &mut Snapshot) -> Result<T, String>,
    ) -> Result<T, String> {
        let kept = self.kept.as_mut().ok_or("history cache missing")?;
        let rebuild = !self.views.is_indexed();
        let result = apply(&mut self.views, &mut kept.state);
        self.measure_views(rebuild);
        result
    }

    fn measure_views(&self, rebuild: bool) {
        self.measure_read_stamp();
        if rebuild {
            self.measure_snapshot();
        }
    }
}

#[cfg(all(test, unix))]
#[path = "read_stamp_tests.rs"]
pub(super) mod tests;
