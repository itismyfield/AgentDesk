use super::*;
use crate::services::discord::runtime_store::{
    AtomicWriteContext,
    durable_publish::{FlushStatus, prepare_critical_stream, retry_published_status},
};
use crate::services::tui_o::shadow::capture::Fingerprint;
use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

pub(super) const CACHE_BUSY: &str = "native control cache busy";
pub(super) const HISTORY_BUSY: &str = "native control history busy";
pub(super) const PUBLICATION_BUSY: &str = "native control publication busy";
pub(super) const CONTROL_CANDIDATE_UNCONFIRMED: &str =
    "native control candidate durability unconfirmed";

#[derive(Clone)]
pub(super) struct Draft {
    state: Arc<Snapshot>,
    shape: u64,
    compare: Option<blake3::Hash>,
    old: Option<blake3::Hash>,
    base: Option<Fingerprint>,
    settled: Arc<OnceLock<Settled>>,
}

enum Settled {
    Published {
        stamp: Option<Fingerprint>,
        digest: blake3::Hash,
    },
    Failed(PendingPublication),
}

impl read_stamp::Cache {
    pub(super) fn settle(&mut self, pending: Option<&mut PendingPublication>) {
        let Some(draft) = self.draft.take() else {
            return;
        };
        match (draft.settled.get(), pending) {
            (Some(Settled::Published { stamp, digest }), _) => {
                self.disk = stamp.clone();
                self.published(draft.state.clone(), *digest, draft.shape);
            }
            (Some(Settled::Failed(failed)), Some(pending)) => {
                if failed.is_some() {
                    *pending = *failed;
                }
            }
            _ => self.draft = Some(draft),
        }
    }
}

impl Registry {
    #[track_caller]
    pub(super) fn locked<T>(
        &self,
        keyless: bool,
        check: impl FnOnce(&Snapshot) -> Result<(), String>,
        apply: impl FnOnce(Ledger<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        self.write_history(None, keyless, check, |ledger, ()| apply(ledger))
    }

    #[track_caller]
    pub(super) fn write_history<T, C>(
        &self,
        ticket: Option<&native::Ticket>,
        keyless: bool,
        check: impl FnOnce(&Snapshot) -> Result<C, String>,
        apply: impl FnOnce(Ledger<'_>, C) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut observation = self.state.locks.observe(ticket);
        std::fs::create_dir_all(self.path.parent().ok_or("history parent missing")?)
            .map_err(|e| e.to_string())?;
        let lock = self.history_lock(ticket, &mut observation.history)?;
        let mut pending = lock_mutex(
            &self.state.pending,
            &mut observation.publication,
            ticket,
            PUBLICATION_BUSY,
        )?;
        let mut cache = lock_mutex(
            &self.state.cached,
            &mut observation.cache,
            ticket,
            CACHE_BUSY,
        )?;
        cache.settle(Some(&mut pending));
        cache.draft = None;
        self.recover_publication(&mut pending, ticket)?;
        drop(pending);
        let stamp = self.stamp()?;
        let present = stamp.is_some();
        cache.refresh_for_write(&self.path)?;
        cache.disk = stamp.clone();
        if keyless && present && cache.legacy() {
            drop(cache);
            return apply(Ledger::V1, check(&Snapshot::default())?);
        }
        let checked = check(cache.state().ok_or("history cache unavailable")?)?;
        let (mut state, before) = cache.snapshot()?;
        let result = apply(Ledger::V2(&mut state), checked)?;
        if ticket.is_none() {
            self.prune_due(&mut state);
        }
        if self.state.encode_fault.load(Ordering::SeqCst) {
            return Err("history encoding failed".into());
        }
        state.drop_lost();
        let shape = state.shape()?;
        if before == Some(shape) {
            drop(cache);
            drop(lock);
            #[cfg(unix)]
            if ticket.is_some() {
                self.confirm_native_durability(stamp)?;
            }
            return Ok(result);
        }
        let draft = Draft {
            state: Arc::new(state),
            shape,
            compare: before.is_none().then(|| cache.digest()).flatten(),
            old: cache.digest(),
            base: stamp,
            settled: Arc::default(),
        };
        cache.draft = Some(draft.clone());
        drop(cache);
        let published = self.publish(&draft, ticket, keyless);
        drop(lock);
        published.map(|()| result)
    }

    #[track_caller]
    fn history_lock<'a, 'b>(
        &self,
        ticket: Option<&native::Ticket>,
        observation: &'a mut lock_observation::Lock<'b>,
    ) -> Result<lock_observation::Guard<'a, 'b, std::fs::File>, String> {
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))
            .map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if ticket.is_some() {
            lock.try_lock().map_err(|error| match error {
                std::fs::TryLockError::WouldBlock => observation.busy(HISTORY_BUSY),
                std::fs::TryLockError::Error(error) => error.to_string(),
            })?;
            return Ok(observation.hold(lock));
        }
        #[cfg(not(unix))]
        let _ = ticket;
        lock.lock().map_err(|e| e.to_string())?;
        Ok(observation.hold(lock))
    }

    fn publish(
        &self,
        draft: &Draft,
        ticket: Option<&native::Ticket>,
        keyless: bool,
    ) -> Result<(), String> {
        let (settled, result) = match self.publish_draft(draft, ticket, keyless) {
            Ok((stamp, digest)) => (Settled::Published { stamp, digest }, Ok(())),
            Err((error, pending)) => (Settled::Failed(pending), Err(error)),
        };
        let _ = draft.settled.set(settled);
        result
    }

    fn publish_draft(
        &self,
        draft: &Draft,
        ticket: Option<&native::Ticket>,
        keyless: bool,
    ) -> Result<(Option<Fingerprint>, blake3::Hash), (String, PendingPublication)> {
        let failed = |error: String| (error, None);
        let unconfirmed = |_| failed(PUBLICATION_UNCONFIRMED.into());
        let context = AtomicWriteContext::new("injected_frames_v2");
        let mut hasher = blake3::Hasher::new();
        let unchanged = if let Some(old) = draft.compare {
            (draft.state.write(&mut hasher)).map_err(|e| failed(e.to_string()))?;
            digest_observation::record_digest(&hasher);
            hasher.finalize() == old
        } else {
            false
        };
        let prepared = if unchanged {
            None
        } else {
            hasher.reset();
            Some(
                prepare_critical_stream(
                    &self.path,
                    |file| draft.state.write(Hashed(file, &mut hasher)),
                    context,
                )
                .map_err(unconfirmed)?,
            )
        };
        let candidate = hasher.finalize();
        if self.stamp().map_err(failed)? != draft.base {
            return Err(failed(PUBLICATION_UNCONFIRMED.into()));
        }
        let status = prepared
            .map(|file| file.publish(&self.path, context))
            .transpose();
        let stamp = if matches!(status, Ok(Some(_))) {
            self.stamp().ok().flatten()
        } else {
            draft.base.clone()
        };
        #[cfg(unix)]
        let status = status.and_then(|status| {
            if status.is_none() && ticket.is_some() {
                self.confirm_native_durability(stamp.clone())?;
            }
            Ok(status)
        });
        let status = status.map_err(unconfirmed)?;
        if matches!(status, Some(FlushStatus::Flushed))
            || (keyless && matches!(status, Some(FlushStatus::UnflushedPlatform)))
            || status.is_none()
        {
            #[cfg(unix)]
            if matches!(status, Some(FlushStatus::Flushed)) {
                *self
                    .state
                    .confirmed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = stamp.clone();
            }
            Ok((stamp, candidate))
        } else {
            Err((
                PUBLICATION_UNCONFIRMED.into(),
                draft.old.map(|old| (old, candidate)),
            ))
        }
    }

    pub(super) fn refresh_read_cache(&self, cache: &mut read_stamp::Cache) -> Result<(), String> {
        if !cache.publishing() {
            cache.refresh(&self.path, std::time::SystemTime::now(), read_stamp::fstat)?;
        } else if cache.legacy() {
            return Err("V2 registration missing".into());
        }
        Ok(())
    }

    pub(super) fn recover_publication(
        &self,
        pending: &mut PendingPublication,
        ticket: Option<&native::Ticket>,
    ) -> Result<(), String> {
        let Some((old, candidate)) = *pending else {
            return Ok(());
        };
        let raw = match std::fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => migration::MISSING.into(),
            Err(error) => return Err(error.to_string()),
        };
        let digest = blake3::hash(raw.as_bytes());
        if digest == candidate {
            let context = AtomicWriteContext::new("injected_frames_v2");
            if retry_published_status(&self.path, context) != FlushStatus::Flushed {
                return Err(if ticket.is_some() {
                    CONTROL_CANDIDATE_UNCONFIRMED
                } else {
                    CANDIDATE_UNCONFIRMED
                }
                .into());
            }
        } else if digest != old {
            return Err("history changed after an unconfirmed publication; preserve both".into());
        }
        *pending = None;
        Ok(())
    }

    pub(super) fn stamp(&self) -> Result<Option<Fingerprint>, String> {
        match std::fs::metadata(&self.path) {
            Ok(meta) => Fingerprint::of(&meta).map(Some).map_err(|e| e.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }
}

pub(super) fn lock_mutex<'a, 'b, T>(
    lock: &'a Mutex<T>,
    observation: &'a mut lock_observation::Lock<'b>,
    ticket: Option<&native::Ticket>,
    busy: &'static str,
) -> Result<lock_observation::Guard<'a, 'b, std::sync::MutexGuard<'a, T>>, String> {
    #[cfg(unix)]
    if ticket.is_some() {
        let guard = match lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(observation.busy(busy)),
        };
        return Ok(observation.hold(guard));
    }
    #[cfg(not(unix))]
    let _ = (ticket, busy);
    Ok(observation.hold(lock.lock().unwrap_or_else(|e| e.into_inner())))
}

struct Hashed<'a>(&'a mut std::fs::File, &'a mut blake3::Hasher);

impl Write for Hashed<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.0.write(bytes)?;
        self.1.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}
