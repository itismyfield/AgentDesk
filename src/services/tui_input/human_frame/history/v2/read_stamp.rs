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
    state: Snapshot,
    legacy: bool,
    #[cfg(all(unix, any(test, feature = "test-support")))]
    revision: u64,
    /// The read descriptor's stamp, kept only once both of its times had settled.
    stamp: Option<Fingerprint>,
}

#[derive(Default)]
pub(super) struct Cache {
    kept: Option<Kept>,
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
        self.kept.as_mut().map(|kept| &mut kept.state)
    }

    fn replace(&mut self, digest: blake3::Hash, decoded: migration::Decoded) {
        let legacy = matches!(decoded, migration::Decoded::Legacy(_));
        let mut state = decoded.into_snapshot();
        state.drop_lost();
        self.kept = Some(Kept {
            digest,
            shape: None,
            state,
            legacy,
            #[cfg(all(unix, any(test, feature = "test-support")))]
            revision: next_revision(),
            stamp: None,
        });
        #[cfg(unix)]
        self.views.invalidate();
    }

    pub(super) fn clear(&mut self) {
        self.kept = None;
        self.measure();
    }

    pub(super) fn take_digest(&mut self) -> Option<blake3::Hash> {
        let digest = self.kept.take().map(|kept| kept.digest);
        self.measure();
        digest
    }

    pub(super) fn changed(&mut self) -> Result<Option<u64>, String> {
        let kept = self.kept.as_mut().ok_or("history cache missing")?;
        kept.state.drop_lost();
        let shape = kept.state.shape()?;
        if kept.shape.is_none() && kept.state.digest()? == kept.digest {
            kept.shape = Some(shape);
        }
        Ok((kept.shape != Some(shape)).then_some(shape))
    }

    pub(super) fn publish(
        &self,
        path: &Path,
        context: crate::services::discord::runtime_store::AtomicWriteContext<'_>,
    ) -> Result<
        (
            crate::services::discord::runtime_store::durable_publish::FlushStatus,
            blake3::Hash,
        ),
        String,
    > {
        use crate::services::discord::runtime_store::durable_publish::critical_publish_stream;
        let state = self.state().ok_or("history cache missing")?;
        let mut hasher = blake3::Hasher::new();
        let status =
            critical_publish_stream(path, |file| state.write(Hashed(file, &mut hasher)), context)?;
        Ok((status, hasher.finalize()))
    }

    pub(super) fn current(&mut self, path: &Path) -> Result<Option<&Snapshot>, String> {
        self.load(path, SystemTime::now(), fstat, true, |_| Ok(()))?;
        Ok(self
            .kept
            .as_ref()
            .filter(|kept| !kept.legacy)
            .map(|kept| &kept.state))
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

    /// Names the bytes a transaction just published from the snapshot it changed.
    pub(super) fn published(&mut self, digest: blake3::Hash, shape: u64) -> Result<(), String> {
        let kept = self.kept.as_mut().ok_or("history cache disappeared")?;
        kept.digest = digest;
        kept.shape = Some(shape);
        kept.stamp = None;
        kept.legacy = false;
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
        self.load(path, now, stat, false, |_| Ok(()))?;
        if self.legacy() {
            return Err("V2 registration missing".into());
        }
        Ok(())
    }

    fn load(
        &mut self,
        path: &Path,
        now: SystemTime,
        stat: impl FnMut(&std::fs::File) -> std::io::Result<Fingerprint>,
        missing_is_empty: bool,
        check: impl FnOnce(&blake3::Hash) -> Result<(), String>,
    ) -> Result<bool, String> {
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

struct Hashed<'a>(&'a mut std::fs::File, &'a mut blake3::Hasher);

impl std::io::Write for Hashed<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = std::io::Write::write(self.0, bytes)?;
        self.1.update(&bytes[..written]);
        Ok(written)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(self.0)
    }
}

impl Registry {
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
