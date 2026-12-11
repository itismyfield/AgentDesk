use super::*;
use crate::services::discord::runtime_store::{
    AtomicWriteContext,
    durable_publish::{FlushStatus, prepare_critical_stream, retry_published_status},
};
use crate::services::tui_o::shadow::capture::Fingerprint;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) const CACHE_BUSY: &str = "native control cache busy";
pub(super) const HISTORY_BUSY: &str = "native control history busy";
pub(super) const PUBLICATION_BUSY: &str = "native control publication busy";
pub(super) const CONTROL_CANDIDATE_UNCONFIRMED: &str =
    "native control candidate durability unconfirmed";

#[derive(Clone)]
pub(super) struct Draft {
    pub(super) state: Arc<Snapshot>,
    pub(super) shape: u64,
    generation: u64,
    published: Arc<AtomicU64>,
    compare: Option<blake3::Hash>,
}

impl Draft {
    fn durable(&self) -> bool {
        self.published.load(Ordering::Relaxed) >= self.generation
    }

    fn belongs_to(&self, cache: &read_stamp::Cache) -> bool {
        cache
            .draft
            .as_ref()
            .is_some_and(|draft| Arc::ptr_eq(&self.published, &draft.published))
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
        self.recover_publication(&mut pending, ticket)?;
        drop(pending);
        let mut cache = lock_mutex(
            &self.state.cached,
            &mut observation.cache,
            ticket,
            CACHE_BUSY,
        )?;
        let stamp = self.stamp()?;
        let present = stamp.is_some();
        if cache.draft.is_none() || cache.disk != stamp {
            cache.draft = None;
            cache.refresh_for_write(&self.path)?;
            cache.disk = stamp.clone();
        }
        if keyless && present && cache.legacy() && cache.draft.is_none() {
            drop(cache);
            return apply(Ledger::V1, check(&Snapshot::default())?);
        }
        let original = cache
            .draft
            .as_ref()
            .map(|draft| &*draft.state)
            .or_else(|| cache.state())
            .ok_or("history cache unavailable")?;
        let checked = check(original)?;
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
        let draft = if before == Some(shape) {
            cache.draft.clone()
        } else {
            cache.generation += 1;
            let draft = Draft {
                state: Arc::new(state),
                shape,
                generation: cache.generation,
                published: cache
                    .draft
                    .as_ref()
                    .map(|draft| draft.published.clone())
                    .unwrap_or_default(),
                compare: before.is_none().then(|| cache.digest()).flatten(),
            };
            cache.draft = Some(draft.clone());
            Some(draft)
        };
        drop(cache);
        drop(lock);
        if let Some(draft) = draft {
            self.publish(&draft, ticket, keyless)?;
        } else {
            #[cfg(unix)]
            if ticket.is_some() {
                self.confirm_native_durability(stamp)?;
            }
        }
        Ok(result)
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
        if draft.durable() {
            return Ok(());
        }
        let result = self.publish_draft(draft, ticket, keyless);
        if result.is_err() {
            let mut cache = self.state.cached.lock().unwrap_or_else(|e| e.into_inner());
            if draft.durable() {
                return Ok(());
            }
            if draft.belongs_to(&cache)
                && cache
                    .draft
                    .as_ref()
                    .is_some_and(|latest| latest.generation == draft.generation)
            {
                cache.draft = None;
            }
        }
        result
    }

    fn publish_draft(
        &self,
        draft: &Draft,
        ticket: Option<&native::Ticket>,
        keyless: bool,
    ) -> Result<(), String> {
        let context = AtomicWriteContext::new("injected_frames_v2");
        let mut hasher = blake3::Hasher::new();
        let unchanged = if let Some(old) = draft.compare {
            draft.state.write(&mut hasher).map_err(|e| e.to_string())?;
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
                .map_err(|_| PUBLICATION_UNCONFIRMED)?,
            )
        };
        let candidate = hasher.finalize();
        let mut observation = self.state.locks.observe(ticket);
        let _lock = self.history_lock(ticket, &mut observation.history)?;
        let mut cache = self.state.cached.lock().unwrap_or_else(|e| e.into_inner());
        if draft.durable() {
            return Ok(());
        }
        if !draft.belongs_to(&cache) || cache.disk != self.stamp()? {
            return Err(PUBLICATION_UNCONFIRMED.into());
        }
        let old = cache.digest();
        let base = cache.disk.clone();
        cache.publishing = true;
        drop(cache);

        let status = prepared
            .map(|file| file.publish(&self.path, context))
            .transpose();
        let stamp = if matches!(status, Ok(Some(_))) {
            self.stamp().ok().flatten()
        } else {
            base
        };
        #[cfg(unix)]
        let status = status.and_then(|status| {
            if status.is_none() && ticket.is_some() {
                self.confirm_native_durability(stamp.clone())?;
            }
            Ok(status)
        });
        let mut pending = self.state.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut cache = self.state.cached.lock().unwrap_or_else(|e| e.into_inner());
        cache.publishing = false;
        let status = status.map_err(|_| PUBLICATION_UNCONFIRMED)?;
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
            cache.disk = stamp;
            cache.published(draft.state.clone(), candidate, draft.shape);
            draft.published.store(draft.generation, Ordering::Relaxed);
            if cache
                .draft
                .as_ref()
                .is_some_and(|latest| latest.generation == draft.generation)
            {
                cache.draft = None;
            }
            Ok(())
        } else {
            *pending = old.map(|old| (old, candidate));
            cache.draft = None;
            Err(PUBLICATION_UNCONFIRMED.into())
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
