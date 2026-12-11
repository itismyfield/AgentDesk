//! The registry's decoded history is reused without reading while the file keeps the stamp its
//! bytes were read under. Only the bytes' digest is kept; a changed snapshot streams to the file.
use super::*;
use crate::services::process_boot::{Gauge, cache};
use crate::services::tui_o::shadow::capture::Fingerprint;
use std::io::Read;
use std::time::{Duration, SystemTime};

/// A later write lands at least this far past a settled time, so no clock tick repeats a stamp.
const SETTLED: Duration = Duration::from_secs(2);

struct Kept {
    digest: blake3::Hash,
    shape: Option<u64>,
    state: Arc<Snapshot>,
    legacy: bool,
    #[cfg(unix)]
    revision: u64,
    /// The read descriptor's stamp, kept only once both of its times had settled.
    stamp: Option<Fingerprint>,
}

#[derive(Default)]
pub(super) struct Cache {
    kept: Option<Kept>,
    pub(super) draft: Option<super::publication::Draft>,
    pub(super) generation: u64,
    pub(super) publishing: bool,
    pub(super) disk: Option<Fingerprint>,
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
    pub(super) fn publishing(&self) -> bool {
        self.publishing || self.draft.is_some()
    }

    pub(super) fn reopen(&mut self) {
        if !self.publishing() {
            self.kept = None;
            #[cfg(unix)]
            self.views.invalidate();
            self.measure();
        }
    }

    pub(super) fn digest(&self) -> Option<blake3::Hash> {
        self.kept.as_ref().map(|kept| kept.digest)
    }

    pub(super) fn state(&self) -> Option<&Snapshot> {
        self.kept.as_ref().map(|kept| &*kept.state)
    }

    fn replace(&mut self, digest: blake3::Hash, decoded: migration::Decoded) {
        let legacy = matches!(decoded, migration::Decoded::Legacy(_));
        let mut state = decoded.into_snapshot();
        state.drop_lost();
        self.kept = Some(Kept {
            digest,
            shape: None,
            state: Arc::new(state),
            legacy,
            #[cfg(unix)]
            revision: next_revision(),
            stamp: None,
        });
        #[cfg(unix)]
        self.views.invalidate();
    }

    pub(super) fn snapshot(&self) -> Result<(Snapshot, Option<u64>), String> {
        if let Some(draft) = &self.draft {
            return Ok(((*draft.state).clone(), Some(draft.shape)));
        }
        let kept = self.kept.as_ref().ok_or("history cache missing")?;
        Ok(((*kept.state).clone(), kept.shape))
    }

    pub(super) fn current(&mut self, path: &Path) -> Result<Option<&Snapshot>, String> {
        if !self.publishing() {
            self.load(path, SystemTime::now(), fstat, true)?;
        }
        Ok(self
            .kept
            .as_ref()
            .filter(|kept| !kept.legacy)
            .map(|kept| &*kept.state))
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

    pub(super) fn legacy(&self) -> bool {
        self.kept.as_ref().is_some_and(|kept| kept.legacy)
    }

    pub(super) fn published(&mut self, state: Arc<Snapshot>, digest: blake3::Hash, shape: u64) {
        if let Some(kept) = &mut self.kept
            && kept.digest == digest
        {
            kept.state = state;
            kept.shape = Some(shape);
            self.measure();
            return;
        }
        self.kept = Some(Kept {
            state,
            digest,
            shape: Some(shape),
            stamp: None,
            legacy: false,
            #[cfg(unix)]
            revision: next_revision(),
        });
        #[cfg(unix)]
        self.views.invalidate();
        self.measure();
    }

    /// Holds the file's current V2 history afterwards, reading it unless the kept stamp still
    /// names the path. The caller holds the history lock; `stat` stamps the file it was read from.
    pub(super) fn refresh(
        &mut self,
        path: &Path,
        now: SystemTime,
        stat: impl FnMut(&std::fs::File) -> std::io::Result<Fingerprint>,
    ) -> Result<(), String> {
        self.load(path, now, stat, false)?;
        if self.legacy() {
            return Err("V2 registration missing".into());
        }
        Ok(())
    }

    pub(super) fn refresh_for_write(&mut self, path: &Path) -> Result<bool, String> {
        self.load(path, SystemTime::now(), fstat, true)
    }

    fn load(
        &mut self,
        path: &Path,
        now: SystemTime,
        stat: impl FnMut(&std::fs::File) -> std::io::Result<Fingerprint>,
        missing_is_empty: bool,
    ) -> Result<bool, String> {
        let stamp = self.kept.as_ref().and_then(|kept| kept.stamp.as_ref());
        if let Some(stamp) = stamp
            && std::fs::metadata(path)
                .is_ok_and(|meta| Fingerprint::of(&meta).ok().as_ref() == Some(stamp))
        {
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
        if self.digest() != Some(digest) {
            let decoded = migration::decode(&raw)?;
            drop(raw);
            self.replace(digest, decoded);
            self.measure();
        }
        if let Some(kept) = &mut self.kept {
            kept.stamp = stamp;
        }
        Ok(present)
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
        let result = self
            .views
            .evidence(Arc::make_mut(&mut kept.state), classify, channel, || {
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
        let result = apply(&mut self.views, Arc::make_mut(&mut kept.state));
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
